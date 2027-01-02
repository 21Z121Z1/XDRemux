//! Cross-platform Photographic Styles + Texture Styles pipeline (Windows /
//! Linux / macOS, zero Apple SPI, zero `ffmpeg`).
//!
//! Strictly requires an HDR Gain Map still input (ProXDR HEIC, ISO HDR HEIC, or
//! Ultra HDR JPEG); pure SDR photos are explicitly rejected. Encodes the 10-bit
//! Main10 4:2:0 Linear Thumbnail in-process via `libheif` + multi-lib `x265`,
//! computes Styles v15 metadata and clean-room CPU Texture Styles v3 statistics,
//! patches Apple MakerNote tag 84 & tag 25 purely in Rust, validates structurally,
//! and publishes atomically.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use xdremux_codec::{
    orient_heif_rgb8, JpegRasterDecodeRequest, PrimaryHeifEncodeRequest, Raster8, RasterPixelFormat,
};
use xdremux_engine::{
    apple_style_maker_apple_dictionary, calibrate_siglip_scene_scores,
    resolve_apple_style_scene_type, AppleL8Mask, AppleSemanticRole, AppleStyleSceneScores,
    ConversionRequest, RasterDecoder, VerificationEvidenceClass,
    APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES,
};
use xdremux_format::{jpeg_exif_tiff, jpeg_image_end, probe_jpeg_frame_profile, Orientation};
use xdremux_heif::{
    attach_portable_semantic_mattes, patch_heif_exif_maker_apple, primary_coded_geometry,
    primary_image_item_id, validate_gain_map_semantics, validate_portable_styles_and_texture_heif,
    AppleSemanticMatteRole, STYLES_IMAGE_PROCESSING_FLAG,
};
use xdremux_metadata::{parse_ultrahdr_gain_map_metadata, probe_exif_camera_facts};

use crate::apple_styles::{
    assemble_styles_graph, derive_portable_styles_state, resize_semantic_matte,
    semantic_matte_dimensions, SEMANTIC_MATTE_MAX_SIZE,
};
use crate::infer_client::{PortableInferClient, PortableInferConfig};
use crate::live_photo::{assemble_jpeg_gain_map, primary_jpeg_icc, ValidatedGainJpeg};
use crate::portable_portrait::display_exif_orientation;
use crate::{publication_parent, AtomicFilePublisher, PortableRuntime, Result, RuntimeError};

const PORTABLE_LINEAR_THUMBNAIL_QUALITY: u8 = 85;

#[derive(Debug, Clone)]
pub struct PortableStylesOptions {
    pub infer: PortableInferConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableStylesFileReceipt {
    pub output: PathBuf,
    pub scene_type: i64,
    pub texture_person_count: usize,
    pub evidence_class: VerificationEvidenceClass,
    pub manifest_sha256: String,
    pub execution_provider: String,
}

impl PortableRuntime {
    /// Convert an HDR Gain Map still photo (ProXDR HEIC, ISO HDR HEIC, or Ultra
    /// HDR JPEG) into a combined Photographic Styles + Texture Styles HEIC
    /// purely cross-platform. Rejects pure SDR inputs.
    pub fn convert_portable_photographic_styles_file(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        options: &PortableStylesOptions,
    ) -> Result<PortableStylesFileReceipt> {
        convert_file(self, source, output.as_ref(), options)
    }
}

pub(crate) fn build_live_still_bytes(
    runtime: &PortableRuntime,
    hdr_base: &[u8],
    staging_dir: &Path,
    options: &PortableStylesOptions,
) -> Result<Vec<u8>> {
    validate_gain_map_semantics(hdr_base).map_err(|error| {
        RuntimeError::external(
            "portable Live Photo Styles requires a valid ISO HDR still",
            error,
        )
    })?;
    let (bytes, _) = build_styles_heic_bytes(runtime, hdr_base, staging_dir, options)?;
    Ok(bytes)
}

struct PortableStylesBuildReceipt {
    scene_type: i64,
    texture_person_count: usize,
    manifest_sha256: String,
    execution_provider: String,
}

pub(crate) fn convert_file(
    runtime: &PortableRuntime,
    source: &[u8],
    output: &Path,
    options: &PortableStylesOptions,
) -> Result<PortableStylesFileReceipt> {
    let parent = publication_parent(output);
    if !parent.is_dir() {
        return Err(RuntimeError::new(
            "portable Photographic Styles publication",
            format!("output parent is not a directory: {}", parent.display()),
        ));
    }

    let hdr_base = prepare_hdr_styles_base(runtime, source)?;
    let staging = tempfile::Builder::new()
        .prefix(".xdremux-portable-styles-")
        .tempdir_in(parent)
        .map_err(|error| RuntimeError::external("portable Styles staging", error))?;

    let (final_bytes, receipt) =
        build_styles_heic_bytes(runtime, &hdr_base, staging.path(), options)?;

    let mut publisher = AtomicFilePublisher::new(output.to_path_buf());
    let published = publisher.publish_bytes(final_bytes)?;
    Ok(PortableStylesFileReceipt {
        output: published,
        scene_type: receipt.scene_type,
        texture_person_count: receipt.texture_person_count,
        evidence_class: VerificationEvidenceClass::PortableStructural,
        manifest_sha256: receipt.manifest_sha256,
        execution_provider: receipt.execution_provider,
    })
}

fn build_styles_heic_bytes(
    runtime: &PortableRuntime,
    hdr_base: &[u8],
    staging_dir: &Path,
    options: &PortableStylesOptions,
) -> Result<(Vec<u8>, PortableStylesBuildReceipt)> {
    const CONTEXT: &str = "portable Photographic Styles";
    let geometry =
        primary_coded_geometry(hdr_base).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let orientation_code = display_exif_orientation(geometry);

    // Decode primary RGB8, orient upright for model inference, and invoke xdremux-infer.
    let primary_id =
        primary_image_item_id(hdr_base).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let coded_raster = runtime
        .heif
        .decode_item_raster(hdr_base, primary_id, RasterPixelFormat::Rgb8)
        .map_err(|error| RuntimeError::external("portable Styles primary decode", error))?;
    let tight_rgb = tighten_rgb8(&coded_raster)?;
    let (display_w, display_h, display_rgb) = orient_heif_rgb8(
        &tight_rgb,
        coded_raster.width,
        coded_raster.height,
        geometry.quarter_turns_ccw,
        geometry.mirror_axis,
        geometry.mirror_before_rotation,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let rgb_path = staging_dir.join("styles-input.rgb");
    fs::write(&rgb_path, &display_rgb)
        .map_err(|error| RuntimeError::external("portable Styles RGB staging", error))?;

    let client = PortableInferClient::new(options.infer.clone());
    let obs = client.infer_styles_and_texture(&rgb_path, display_w, display_h, staging_dir)?;

    let (matte_w, matte_h) = semantic_matte_dimensions(
        geometry.width,
        geometry.height,
        orientation_code,
        SEMANTIC_MATTE_MAX_SIZE,
    )?;

    let mut styles_masks = BTreeMap::new();
    for (engine_role, key) in [
        (AppleSemanticRole::Person, "person"),
        (AppleSemanticRole::Skin, "skin"),
        (AppleSemanticRole::Sky, "sky"),
    ] {
        let raw = obs.masks.get(key).ok_or_else(|| {
            RuntimeError::new(
                CONTEXT,
                format!("xdremux-infer omitted required '{key}' mask"),
            )
        })?;
        let resized = resize_semantic_matte(raw, matte_w, matte_h)?;
        styles_masks.insert(engine_role, resized);
    }

    let scene_scores = match obs.scene_logits {
        Some(logits) => calibrate_siglip_scene_scores(logits)
            .map_err(|error| RuntimeError::external("portable Styles scene calibration", error))?,
        None => AppleStyleSceneScores {
            food: 0.0,
            sunset: 0.0,
            indoor: 0.0,
            outdoor: 0.0,
        },
    };
    let scene_decision = resolve_apple_style_scene_type(scene_scores)
        .map_err(|error| RuntimeError::external("portable Styles scene policy", error))?;

    // Derive Styles v15 plist, coded Apple Log RGB16LE thumbnail, and upright
    // Display P3 linear analysis raster (shared with Texture CPU statistics).
    let state = derive_portable_styles_state(hdr_base, &styles_masks, scene_scores)?;

    // Encode 10-bit Main10 4:2:0 Linear Thumbnail in-process via libheif + x265.
    let linear_thumbnail = runtime
        .heif
        .encode_main10_linear_thumbnail(
            state.thumbnail_width,
            state.thumbnail_height,
            &state.thumbnail_codes,
            PORTABLE_LINEAR_THUMBNAIL_QUALITY,
        )
        .map_err(|error| {
            RuntimeError::external("portable Main10 Linear Thumbnail encode", error)
        })?;

    // Encode and attach the 3 Styles semantic mattes.
    let mut encoded_mattes = Vec::with_capacity(APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES.len());
    for role in APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES {
        let mask = styles_masks
            .get(&role)
            .ok_or_else(|| RuntimeError::new(CONTEXT, format!("missing resized {role:?} matte")))?;
        let raster = Raster8::new(
            mask.width,
            mask.height,
            mask.width as usize,
            RasterPixelFormat::Mono8,
            mask.pixels.clone(),
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let carrier = runtime
            .heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let heif_role = match role {
            AppleSemanticRole::Person => AppleSemanticMatteRole::PortraitEffects,
            AppleSemanticRole::Skin => AppleSemanticMatteRole::Skin,
            AppleSemanticRole::Sky => AppleSemanticMatteRole::Sky,
            AppleSemanticRole::Hair => AppleSemanticMatteRole::Hair,
            AppleSemanticRole::Teeth => AppleSemanticMatteRole::Teeth,
            AppleSemanticRole::Glasses => AppleSemanticMatteRole::Glasses,
        };
        encoded_mattes.push((heif_role, carrier));
    }
    let matte_refs: Vec<(AppleSemanticMatteRole, &[u8])> = encoded_mattes
        .iter()
        .map(|(role, bytes)| (*role, bytes.as_slice()))
        .collect();
    let semantic_base = attach_portable_semantic_mattes(hdr_base, &matte_refs)
        .map_err(|error| RuntimeError::external("portable Styles semantic mattes", error))?
        .bytes;

    // Assemble Styles v15 metadata + neutral Style Delta Map + Main10 Linear Thumbnail.
    let styles_assembled = assemble_styles_graph(
        &semantic_base,
        state.geometry,
        &state.property_list,
        &linear_thumbnail,
    )?;

    // Patch MakerApple tag 84 (SmartStyle edit state) + tag 25 Styles flag.
    let maker_apple_dict = apple_style_maker_apple_dictionary();
    let expected_tag84 = maker_apple_dict.get("84").ok_or_else(|| {
        RuntimeError::new(CONTEXT, "canonical MakerApple tag 84 dictionary is missing")
    })?;
    let styles_with_maker = patch_heif_exif_maker_apple(
        &styles_assembled,
        Some(expected_tag84),
        Some(STYLES_IMAGE_PROCESSING_FLAG),
    )
    .map_err(|error| RuntimeError::external("portable Styles MakerApple tag 84", error))?;

    // Compute clean-room CPU Texture Styles v3 metadata + 13+N masks + tag 25 0x0020_2000.
    let (final_bytes, texture_person_count) = crate::portable_texture::generate_and_assemble(
        &runtime.heif,
        &styles_with_maker,
        &state.analysis_sdr_linear_p3,
        &obs,
    )?;

    // Pure-Rust structural validation before publication.
    let _ = validate_portable_styles_and_texture_heif(&final_bytes, expected_tag84).map_err(
        |error| RuntimeError::external("portable Styles + Texture structural validation", error),
    )?;
    let maker_state = xdremux_heif::read_heif_maker_apple_state(&final_bytes)
        .map_err(|error| RuntimeError::external("portable Styles MakerApple readback", error))?;
    let mut observed_maker = BTreeMap::new();
    if let Some(tag84) = maker_state.tag84_smart_style {
        observed_maker.insert("84".to_owned(), tag84);
    }
    crate::apple_styles::validate_maker_apple_properties(&maker_apple_dict, &observed_maker)?;

    Ok((
        final_bytes,
        PortableStylesBuildReceipt {
            scene_type: i64::from(scene_decision.scene_type),
            texture_person_count,
            manifest_sha256: obs.manifest_sha256,
            execution_provider: obs.execution_provider,
        },
    ))
}

fn strip_trailing_non_isobmff_bytes(heif: Vec<u8>) -> Result<Vec<u8>> {
    let scan = xdremux_format::isobmff::scan_top_level_boxes(&heif)
        .map_err(|error| RuntimeError::external("portable Styles HEIF scan", error))?;
    if scan.trailing_range.is_empty() {
        return Ok(heif);
    }
    Ok(heif[..scan.trailing_range.start].to_vec())
}

fn prepare_hdr_styles_base(runtime: &PortableRuntime, source: &[u8]) -> Result<Vec<u8>> {
    const CONTEXT: &str = "portable Photographic Styles source";
    // 1. ProXDR HEIC -> canonical ISO HDR HEIC (trim any non-ISOBMFF vendor tail).
    if runtime.analyze_proxdr(source).is_ok() {
        let converted = runtime
            .convert_proxdr_bytes(source, ConversionRequest::default(), |_| {})?
            .bytes;
        return strip_trailing_non_isobmff_bytes(converted);
    }
    // 2. Existing ISO HDR HEIC -> keep byte-for-byte base & Gain Map.
    if validate_gain_map_semantics(source).is_ok() {
        return strip_trailing_non_isobmff_bytes(source.to_vec());
    }
    // 3. Ultra HDR JPEG -> canonical ISO HDR HEIC; reject pure SDR JPEG!
    if source.starts_with(&[0xff, 0xd8]) {
        let primary_end = jpeg_image_end(source, 0)
            .map_err(|error| RuntimeError::external("Styles JPEG primary boundary", error))?;
        let primary = &source[..primary_end];
        let mut search = primary_end;
        let mut gain_jpeg = None;
        while search + 2 <= source.len() {
            let Some(rel) = source[search..].windows(2).position(|w| w == [0xff, 0xd8]) else {
                break;
            };
            let start = search + rel;
            let Ok(end) = jpeg_image_end(source, start) else {
                search = start + 2;
                continue;
            };
            let candidate = &source[start..end];
            if let Some(metadata) = parse_ultrahdr_gain_map_metadata(candidate)
                .map_err(|error| RuntimeError::external("Ultra HDR gain-map metadata", error))?
            {
                gain_jpeg = Some(ValidatedGainJpeg {
                    bytes: candidate,
                    metadata,
                });
                break;
            }
            search = start + 2;
        }
        let Some(gain) = gain_jpeg else {
            return Err(RuntimeError::new(
                CONTEXT,
                "Photographic Styles requires an HDR Gain Map source (ProXDR HEIC, ISO HDR HEIC, or Ultra HDR JPEG); pure SDR JPEG is not supported",
            ));
        };
        let profile = probe_jpeg_frame_profile(primary)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let raster = runtime
            .jpeg
            .decode_raster(&JpegRasterDecodeRequest {
                data: primary.to_vec(),
                format: RasterPixelFormat::Rgb8,
            })
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        if (raster.width, raster.height) != (u32::from(profile.width), u32::from(profile.height)) {
            return Err(RuntimeError::new(
                CONTEXT,
                "decoded JPEG dimensions differ from SOF",
            ));
        }
        let exif_tiff = jpeg_exif_tiff(primary)
            .map_err(|error| RuntimeError::external("Styles JPEG EXIF", error))?;
        let exif_orient = match exif_tiff.as_deref() {
            Some(tiff) => probe_exif_camera_facts(tiff)
                .map_err(|error| RuntimeError::external("Styles JPEG EXIF", error))?
                .orientation
                .unwrap_or(1),
            None => 1,
        };
        let orientation = Orientation::from_exif(u16::from(exif_orient))
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let icc = primary_jpeg_icc(primary, gain.metadata.uses_iso_colorimetry)?;
        let mut req = PrimaryHeifEncodeRequest::live_photo(raster, icc);
        if let Some(tiff) = exif_tiff {
            req = req.with_exif_tiff(tiff);
        }
        let base_heif = runtime
            .heif
            .encode_oriented_primary_heif(&req, orientation)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        return assemble_jpeg_gain_map(&runtime.jpeg, &runtime.heif, &base_heif, &gain, Ok);
    }

    Err(RuntimeError::new(
        CONTEXT,
        "Photographic Styles requires an HDR Gain Map source (ProXDR HEIC, ISO HDR HEIC, or Ultra HDR JPEG); pure SDR photos are not supported",
    ))
}

pub(crate) fn tighten_rgb8(raster: &Raster8) -> Result<Vec<u8>> {
    if raster.format != RasterPixelFormat::Rgb8 {
        return Err(RuntimeError::new(
            "portable Styles primary decode",
            "expected RGB8 raster",
        ));
    }
    let row_bytes = raster.width as usize * 3;
    if raster.bytes_per_row == row_bytes {
        return Ok(raster.data.clone());
    }
    let mut out = Vec::with_capacity(row_bytes * raster.height as usize);
    for row in raster
        .data
        .chunks_exact(raster.bytes_per_row)
        .take(raster.height as usize)
    {
        out.extend_from_slice(&row[..row_bytes]);
    }
    Ok(out)
}

#[allow(dead_code)]
fn _ensure_mask_import(_: &AppleL8Mask) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use xdremux_engine::PortableModelProfile;

    fn write_stub_styles_helper(dir: &Path) -> PathBuf {
        let path = dir.join("fake-styles-infer.py");
        let script = r#"#!/usr/bin/env python3
import hashlib, json, pathlib, sys

for line in sys.stdin:
    req = json.loads(line)
    op = req.get("operation")
    if op == "infer-styles-and-texture":
        stage = pathlib.Path(req["staging_dir"])
        w = int(req["width"])
        h = int(req["height"])
        mw = max(32, (w // 4) & ~1)
        mh = max(32, (h // 4) & ~1)
        masks = {}
        for role, val in [
            ("person", 230), ("skin", 190), ("sky", 60),
            ("hair", 150), ("faceskin", 210), ("glasses", 0), ("teeth", 0)
        ]:
            raw = bytearray(mw * mh)
            if val > 0:
                x0, x1 = mw // 4, (3 * mw) // 4
                fill = bytes([val]) * (x1 - x0)
                for y in range(mh // 4, (3 * mh) // 4):
                    raw[y * mw + x0 : y * mw + x1] = fill
            p = stage / f"{role}.l8"
            p.write_bytes(raw)
            masks[role] = {
                "path": str(p), "width": mw, "height": mh,
                "sha256": hashlib.sha256(raw).hexdigest(), "byte_len": len(raw)
            }
        # One person instance covering center face region
        inst_raw = bytearray(mw * mh)
        x0, x1 = mw // 4, (3 * mw) // 4
        fill = bytes([240]) * (x1 - x0)
        for y in range(mh // 4, (3 * mh) // 4):
            inst_raw[y * mw + x0 : y * mw + x1] = fill
        ip = stage / "person_instance_0.l8"
        ip.write_bytes(inst_raw)
        instances = {
            "person_instance_0": {
                "path": str(ip), "width": mw, "height": mh,
                "sha256": hashlib.sha256(inst_raw).hexdigest(), "byte_len": len(inst_raw)
            }
        }
        # Deterministic 76-point face in center [0.35..0.65, 0.30..0.65]
        lm = [[0.50, 0.45]] * 76
        # Left eye (0..6), right eye (7..13)
        for i in range(7):
            lm[i] = [0.42 + (i % 3) * 0.015, 0.40 + (i // 3) * 0.01]
            lm[7 + i] = [0.55 + (i % 3) * 0.015, 0.40 + (i // 3) * 0.01]
        # Left eyebrow (14..19), right eyebrow (20..25)
        for i in range(6):
            lm[14 + i] = [0.40 + i * 0.012, 0.36]
            lm[20 + i] = [0.53 + i * 0.012, 0.36]
        # Outer lips (26..39), inner lips (40..45)
        for i in range(14):
            lm[26 + i] = [0.45 + (i % 7) * 0.015, 0.55 + (i // 7) * 0.025]
        for i in range(6):
            lm[40 + i] = [0.47 + (i % 3) * 0.02, 0.56 + (i // 3) * 0.015]
        # Nose (46..58)
        for i in range(13):
            lm[46 + i] = [0.48 + (i % 3) * 0.02, 0.43 + (i // 3) * 0.02]
        # Jawline (59..75)
        for i in range(17):
            lm[59 + i] = [0.38 + i * 0.015, 0.60 - abs(i - 8) * 0.01]
        print(json.dumps({
            "schema_version": 1, "ok": True,
            "styles_and_texture": {
                "manifest_sha256": "c" * 64,
                "execution_provider": "StubCPU",
                "masks": masks,
                "person_instances": instances,
                "faces": [{
                    "bbox_xywh": [0.35, 0.30, 0.30, 0.35],
                    "confidence": 0.98,
                    "pose_deg": [1.0, -2.0, 0.5],
                    "landmarks_76": lm
                }],
                "hands": [],
                "scene_logits": {
                    "food": 0.02, "sunset": 0.01, "indoor": 0.03,
                    "outdoor": 0.25, "neutral": 0.05
                }
            }
        }), flush=True)
"#;
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn portable_styles_rejects_pure_sdr_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let helper = write_stub_styles_helper(dir.path());
        let mut sdr_jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut sdr_jpeg, 90)
            .encode(
                &vec![128_u8; 64 * 64 * 3],
                64,
                64,
                jpeg_encoder::ColorType::Rgb,
            )
            .unwrap();
        let runtime = PortableRuntime::new();
        let err = runtime
            .convert_portable_photographic_styles_file(
                &sdr_jpeg,
                dir.path().join("out.heic"),
                &PortableStylesOptions {
                    infer: PortableInferConfig {
                        executable: helper,
                        models_dir: dir.path().to_path_buf(),
                        profile: PortableModelProfile::Standard,
                        allow_research_models: false,
                        timeout: Duration::from_secs(10),
                    },
                },
            )
            .expect_err("pure SDR must be rejected by Styles");
        assert!(err.to_string().contains("pure SDR"), "{err}");
    }

    #[test]
    fn portable_styles_and_texture_converts_committed_proxdr_fixture_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let helper = write_stub_styles_helper(dir.path());
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic");
        let source = fs::read(fixture).unwrap();
        let output = dir.path().join("portable-styles-texture.heic");

        let runtime = PortableRuntime::new();
        let receipt = runtime
            .convert_portable_photographic_styles_file(
                &source,
                &output,
                &PortableStylesOptions {
                    infer: PortableInferConfig {
                        executable: helper,
                        models_dir: dir.path().to_path_buf(),
                        profile: PortableModelProfile::Standard,
                        allow_research_models: false,
                        timeout: Duration::from_secs(60),
                    },
                },
            )
            .expect("portable Styles + Texture conversion must succeed on ProXDR fixture");

        assert_eq!(receipt.texture_person_count, 1);
        assert_eq!(
            receipt.evidence_class,
            VerificationEvidenceClass::PortableStructural
        );
        let report = crate::validate_portable_styles_file(&output)
            .expect("pure-Rust Styles + Texture validator must pass");
        assert!(report.has_styles_metadata);
        assert!(report.has_texture_metadata);
        assert_eq!(report.evidence_class, "portable-structural");
        assert!(report.texture_aux_count >= 12);
        assert_eq!(
            report.maker_apple_tag25_flags.unwrap_or(0)
                & xdremux_heif::TEXTURE_IMAGE_PROCESSING_FLAGS,
            xdremux_heif::TEXTURE_IMAGE_PROCESSING_FLAGS
        );

        #[cfg(target_os = "macos")]
        {
            let adapter = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.build/debug/xdremux-apple-adapter");
            if adapter.is_file() {
                crate::validate_apple_styles_file(&adapter, &output).expect(
                    "macOS 27 native ImageIO + Texture oracle must accept portable Styles + Texture HEIC",
                );
                // Also verify Apple's real macOS 27 Styles reverse-decode pipeline decodes our
                // in-process libheif Main10 Linear Thumbnail + Style Delta + Style Metadata.
                let final_bytes = fs::read(&output).unwrap();
                let resources =
                    xdremux_heif::extract_style_reconstruction_resources(&final_bytes).unwrap();
                let reverse_dir = dir.path().join("native-reverse");
                fs::create_dir_all(&reverse_dir).unwrap();
                fs::write(reverse_dir.join("styles.plist"), &resources.metadata).unwrap();
                fs::write(
                    reverse_dir.join("linear.heic"),
                    &resources.linear_thumbnail_heif,
                )
                .unwrap();
                fs::write(reverse_dir.join("delta.heic"), &resources.delta_map_heif).unwrap();
                let client = crate::apple_adapter::AppleAdapterClient::new(adapter.clone());
                let reverse = client
                    .styles_primitive(&serde_json::json!({
                        "schema_version": 2,
                        "operation": "styles-decode-reverse",
                        "input_path": output,
                        "output_path": reverse_dir,
                        "max_edge": 256,
                        "supported_metadata_versions": [15, 16]
                    }))
                    .expect("macOS 27 XDStylesNative must decode portable Main10 linear thumbnail and Styles metadata");
                assert!(
                    reverse["globalToneCurveData"].as_u64().unwrap_or(0) == 256 * 4,
                    "unexpected Styles reverse-decode response: {reverse}"
                );
                let aux = runtime
                    .apple_image_auxiliary_facts(&adapter, &output)
                    .expect("macOS ImageIO must read portable Styles auxiliary graph");
                assert!(
                    aux.iso_gain_map && aux.portrait_effects_matte && aux.skin_matte,
                    "macOS ImageIO Styles auxiliary mismatch: {aux:?}"
                );
            }
        }
    }
}
