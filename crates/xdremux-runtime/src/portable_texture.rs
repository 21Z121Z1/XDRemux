//! Cross-platform clean-room Texture Styles generator and HEIF assembler.
//!
//! Computes all 3 Texture effect statistic groups (`Mattify`,
//! `UnderEyeBrightening`, `SkinSmoothingStandalone`) purely on CPU from the
//! upright extended-linear Display P3 analysis image, constructs the 13
//! semantic masks + matched per-person instance masks, encodes each L8 mask
//! losslessly via `libheif`, and assembles the version-3 Texture HEIF graph
//! (including MakerApple tag 25 `0x0020_2000`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use xdremux_codec::{
    orient_heif_rgb8, orient_heif_rgb_f32, JpegRasterDecodeRequest, LibHeifProvider, Raster8,
    RasterPixelFormat, ZuneJpegProvider,
};
use xdremux_engine::{
    apple_texture_property_list, build_texture_person_plist_value, compute_texture_person_stats,
    derive_clean_room_teeth_mask_l8, match_faces_to_person_instances,
    rasterize_normalized_hulls_l8, AppleL8Mask, RasterDecoder, TextureFaceObservation,
    TextureMaskSet, TextureNormalizedPoint,
};
use xdremux_hdr::SceneLinearRgb;
use xdremux_heif::{assemble_portable_texture_styles_heif, PortableTextureStyleMask};

use crate::infer_client::{PortableInferClient, PortableInferConfig, PortableStylesObservations};
use crate::portable_portrait::resize_l8_bilinear;
use crate::{Result, RuntimeError};

const HAIR_AUX_URI: &str = "urn:com:apple:photo:2019:aux:semantichairmatte";
const PERSON_INSTANCE_AUX_URI: &str = "tag:apple.com,2026:photo:aux:semanticpersoninstances";

struct EncodedTextureMask {
    auxiliary_type: String,
    matte_heif: Vec<u8>,
    instance_reference_key: Option<String>,
}

/// Generate clean-room Texture Styles metadata and auxiliary masks on top of
/// an already-assembled HDR Photographic Styles HEIC.
///
/// Returns `(assembled_heic_bytes, matched_person_count)`.
pub(crate) fn generate_and_assemble(
    heif: &LibHeifProvider,
    styles_heif: &[u8],
    analysis_sdr_linear_p3: &SceneLinearRgb,
    obs: &PortableStylesObservations,
) -> Result<(Vec<u8>, usize)> {
    const CONTEXT: &str = "portable Texture Styles";
    let w = analysis_sdr_linear_p3.width;
    let h = analysis_sdr_linear_p3.height;
    let w_u32 =
        u32::try_from(w).map_err(|_| RuntimeError::new(CONTEXT, "analysis width exceeds u32"))?;
    let h_u32 =
        u32::try_from(h).map_err(|_| RuntimeError::new(CONTEXT, "analysis height exceeds u32"))?;
    let plane_len = w
        .checked_mul(h)
        .ok_or_else(|| RuntimeError::new(CONTEXT, "analysis pixel count overflows"))?;
    if plane_len == 0 || analysis_sdr_linear_p3.samples.len() != plane_len * 3 {
        return Err(RuntimeError::new(
            CONTEXT,
            "invalid Display P3 linear analysis raster",
        ));
    }

    let resized_or_zero = |key: &str| -> Result<Vec<u8>> {
        if let Some(mask) = obs.masks.get(key) {
            Ok(resize_l8_bilinear(mask, w_u32, h_u32)?.pixels)
        } else {
            Ok(vec![0_u8; plane_len])
        }
    };

    let skin = resized_or_zero("skin")?;
    let hair = resized_or_zero("hair")?;
    let person = resized_or_zero("person")?;
    let glasses = resized_or_zero("glasses")?;

    // Face-skin mask: prefer dedicated face-skin observation intersected with
    // detected face bounds, falling back to general skin intersected with face
    // bounds when no dedicated face-skin channel is present.
    let raw_faceskin = if let Some(fs) = obs.masks.get("faceskin") {
        let resized = resize_l8_bilinear(fs, w_u32, h_u32)?.pixels;
        if resized.iter().any(|&v| v > 0) {
            resized
        } else {
            skin.clone()
        }
    } else {
        skin.clone()
    };
    let face_skin = intersect_mask_with_faces(&raw_faceskin, w, h, &obs.faces);
    let non_face_skin: Vec<u8> = skin
        .iter()
        .zip(&face_skin)
        .map(|(&s, &f)| s.saturating_sub(f))
        .collect();

    // Landmark convex-hull protection masks (nose 46..=58, outer lips 26..=39,
    // left eyebrow 14..=19 + right eyebrow 20..=25).
    let nose_groups: Vec<&[TextureNormalizedPoint]> =
        obs.faces.iter().map(|f| &f.landmarks_76[46..=58]).collect();
    let lips_groups: Vec<&[TextureNormalizedPoint]> =
        obs.faces.iter().map(|f| &f.landmarks_76[26..=39]).collect();
    let eyebrow_groups: Vec<&[TextureNormalizedPoint]> = obs
        .faces
        .iter()
        .flat_map(|f| [&f.landmarks_76[14..=19], &f.landmarks_76[20..=25]])
        .collect();

    let nose = rasterize_normalized_hulls_l8(&nose_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;
    let lips = rasterize_normalized_hulls_l8(&lips_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;
    let eyebrows = rasterize_normalized_hulls_l8(&eyebrow_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    // Teeth mask: use SAM / explicit teeth observation when present and non-empty,
    // otherwise use the clean-room inner-lip whiteness/low-chroma detector.
    let teeth = match obs.masks.get("teeth") {
        Some(mask) if mask.pixels.iter().any(|&v| v > 0) => {
            resize_l8_bilinear(mask, w_u32, h_u32)?.pixels
        }
        _ => derive_clean_room_teeth_mask_l8(&analysis_sdr_linear_p3.samples, w, h, &obs.faces)
            .map_err(|msg| RuntimeError::new(CONTEXT, msg))?,
    };

    // Hands mask from optional hand observations (honest empty when none detected).
    let hand_groups: Vec<&[TextureNormalizedPoint]> = obs.hands.iter().map(Vec::as_slice).collect();
    let hands = rasterize_normalized_hulls_l8(&hand_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    // Optional ears & tattoo regions stay explicitly empty (honest zero masks).
    let ears = vec![0_u8; plane_len];
    let tattoos = vec![0_u8; plane_len];

    // Prepare per-person instance masks resized to analysis resolution.
    let mut resized_instances: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, inst_mask) in &obs.person_instances {
        let pixels = resize_l8_bilinear(inst_mask, w_u32, h_u32)?.pixels;
        if pixels.iter().any(|&v| v > 0) {
            resized_instances.push((name.clone(), pixels));
        }
    }
    if resized_instances.is_empty() && !obs.faces.is_empty() && person.iter().any(|&v| v > 0) {
        resized_instances.push(("person_instance_0".to_owned(), person.clone()));
    }

    let instance_slices: Vec<&[u8]> = resized_instances
        .iter()
        .map(|(_, pixels)| pixels.as_slice())
        .collect();
    let face_rois: Vec<xdremux_engine::TextureNormalizedRect> =
        obs.faces.iter().map(|f| f.face_roi).collect();
    let matches = match_faces_to_person_instances(&face_rois, &instance_slices, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    let mut plist_people = Vec::with_capacity(matches.len());
    let mut matched_instance_masks: Vec<(String, Vec<u8>)> = Vec::with_capacity(matches.len());

    for (idx, matched) in matches.iter().enumerate() {
        let face = &obs.faces[matched.face_index];
        let inst_pixels = &resized_instances[matched.instance_index].1;
        let mask_set = TextureMaskSet {
            width: w,
            height: h,
            face_skin: &face_skin,
            skin: &skin,
            person_instance: inst_pixels,
            hair: &hair,
            nose: &nose,
            lips: &lips,
            glasses: &glasses,
            ears: &ears,
            tattoos: &tattoos,
        };
        let stats = compute_texture_person_stats(&analysis_sdr_linear_p3.samples, &mask_set, face)
            .map_err(|msg| RuntimeError::new("portable Texture statistics", msg))?;
        let face_id = (idx + 1) as u64;
        let reference_key = format!("DerivedPortableInstance{}", idx + 1);
        plist_people.push(build_texture_person_plist_value(
            face_id,
            &reference_key,
            face,
            &stats,
            w_u32,
            h_u32,
        ));
        matched_instance_masks.push((reference_key, inst_pixels.clone()));
    }

    let texture_plist = apple_texture_property_list(&plist_people)
        .map_err(|error| RuntimeError::external("portable Texture plist", error))?;

    // Encode all 13 canonical Texture semantic masks + N matched person instances.
    let semantic_entries: BTreeMap<&str, &[u8]> = BTreeMap::from([
        (
            "tag:apple.com,2026:photo:aux:semanticskinmattev2",
            skin.as_slice(),
        ),
        (HAIR_AUX_URI, hair.as_slice()),
        (
            "tag:apple.com,2026:photo:aux:semanticteethmattev2",
            teeth.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticglassesmattev2",
            glasses.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticpersonmatte",
            person.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticfaceskinmatte",
            face_skin.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticnonfaceskinmatte",
            non_face_skin.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticnosematte",
            nose.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticlipsmatte",
            lips.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticeyebrowsmatte",
            eyebrows.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semantichandsmatte",
            hands.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticearsmatte",
            ears.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semantictattoomatte",
            tattoos.as_slice(),
        ),
    ]);

    let mut encoded_masks =
        Vec::with_capacity(semantic_entries.len() + matched_instance_masks.len());
    for (uri, pixels) in semantic_entries {
        let raster = Raster8::new(w_u32, h_u32, w, RasterPixelFormat::Mono8, pixels.to_vec())
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let matte_heif = heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        encoded_masks.push(EncodedTextureMask {
            auxiliary_type: uri.to_owned(),
            matte_heif,
            instance_reference_key: None,
        });
    }
    for (reference_key, pixels) in matched_instance_masks {
        let raster = Raster8::new(w_u32, h_u32, w, RasterPixelFormat::Mono8, pixels)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let matte_heif = heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        encoded_masks.push(EncodedTextureMask {
            auxiliary_type: PERSON_INSTANCE_AUX_URI.to_owned(),
            matte_heif,
            instance_reference_key: Some(reference_key),
        });
    }

    let mask_refs: Vec<PortableTextureStyleMask<'_>> = encoded_masks
        .iter()
        .map(|entry| PortableTextureStyleMask {
            auxiliary_type: &entry.auxiliary_type,
            matte_heif: &entry.matte_heif,
            instance_reference_key: entry.instance_reference_key.as_deref(),
        })
        .collect();

    let assembled = assemble_portable_texture_styles_heif(styles_heif, &texture_plist, &mask_refs)
        .map_err(|error| RuntimeError::external("portable Texture HEIF assembly", error))?;

    Ok((assembled, plist_people.len()))
}

fn intersect_mask_with_faces(
    mask: &[u8],
    width: usize,
    height: usize,
    faces: &[TextureFaceObservation],
) -> Vec<u8> {
    if faces.is_empty() {
        return vec![0_u8; width * height];
    }
    let mut out = vec![0_u8; width * height];
    for face in faces {
        let roi = face.face_roi.clamped_unit();
        let x0 = (roi.x * width as f64).floor().clamp(0.0, width as f64) as usize;
        let x1 = ((roi.x + roi.width) * width as f64)
            .ceil()
            .clamp(0.0, width as f64) as usize;
        let y0 = (roi.y * height as f64).floor().clamp(0.0, height as f64) as usize;
        let y1 = ((roi.y + roi.height) * height as f64)
            .ceil()
            .clamp(0.0, height as f64) as usize;
        for y in y0..y1 {
            let row = y * width;
            for x in x0..x1 {
                out[row + x] = out[row + x].max(mask[row + x]);
            }
        }
    }
    out
}

/// Coded-coordinate DNG preview inputs for portable Texture Styles generation.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct DngPreviewTextureInput<'a> {
    pub primary_jpeg: &'a [u8],
    pub expected_width: u32,
    pub expected_height: u32,
    pub orientation: u8,
    pub coded_linear_p3_base: &'a [[f32; 3]],
    pub base_width: u32,
    pub base_height: u32,
}

/// Generate clean-room Texture Styles for a DNG's embedded Display P3 preview
/// JPEG and assemble them onto an already-assembled DNG Photographic Styles HEIC.
///
/// The preview JPEG and Display P3 linear guide are oriented upright (EXIF 1 or
/// 6) before calling `xdremux-infer` and computing CPU Texture statistics,
/// matching PR #121's portable Texture pipeline.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn generate_and_assemble_for_dng_preview(
    heif: &LibHeifProvider,
    styles_heif: &[u8],
    preview: &DngPreviewTextureInput<'_>,
    infer_config: &PortableInferConfig,
    staging: &Path,
) -> Result<(Vec<u8>, usize)> {
    const CONTEXT: &str = "DNG portable Texture Styles";
    let quarter_turns_ccw = match preview.orientation {
        1 => 0,
        6 => 3,
        other => {
            return Err(RuntimeError::new(
                CONTEXT,
                format!("unsupported DNG preview orientation {other}; expected 1 or 6"),
            ));
        }
    };
    let base_pixels = usize::try_from(preview.base_width)
        .ok()
        .and_then(|w| {
            usize::try_from(preview.base_height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .ok_or_else(|| RuntimeError::new(CONTEXT, "DNG base guide dimensions overflow"))?;
    if preview.base_width == 0
        || preview.base_height == 0
        || preview.coded_linear_p3_base.len() != base_pixels
        || !preview
            .coded_linear_p3_base
            .as_flattened()
            .iter()
            .all(|v| v.is_finite())
    {
        return Err(RuntimeError::new(
            CONTEXT,
            "invalid DNG Display P3 linear base guide",
        ));
    }

    let infer_dir = staging.join("texture-portable");
    fs::create_dir(&infer_dir).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let rgb_path = infer_dir.join("styles-input.rgb");
    let (display_w, display_h) = {
        let coded_raster = ZuneJpegProvider::new()
            .decode_raster(&JpegRasterDecodeRequest {
                data: preview.primary_jpeg.to_vec(),
                format: RasterPixelFormat::Rgb8,
            })
            .map_err(|error| RuntimeError::external("DNG preview JPEG decode", error))?;
        if (coded_raster.width, coded_raster.height)
            != (preview.expected_width, preview.expected_height)
        {
            return Err(RuntimeError::new(
                CONTEXT,
                format!(
                    "decoded DNG preview JPEG dimensions {}x{} disagree with expected {}x{}",
                    coded_raster.width,
                    coded_raster.height,
                    preview.expected_width,
                    preview.expected_height
                ),
            ));
        }
        let tight_rgb = crate::portable_styles::tighten_rgb8(&coded_raster)?;
        drop(coded_raster);
        let (display_w, display_h, display_rgb) = orient_heif_rgb8(
            &tight_rgb,
            preview.expected_width,
            preview.expected_height,
            quarter_turns_ccw,
            None,
            false,
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        drop(tight_rgb);
        fs::write(&rgb_path, &display_rgb)
            .map_err(|error| RuntimeError::external("DNG portable Texture RGB staging", error))?;
        (display_w, display_h)
    };

    let client = PortableInferClient::new(infer_config.clone());
    let obs = client.infer_styles_and_texture(&rgb_path, display_w, display_h, &infer_dir)?;
    let _ = fs::remove_file(&rgb_path);

    let (analysis_w, analysis_h, analysis_samples) = orient_heif_rgb_f32(
        preview.coded_linear_p3_base.as_flattened(),
        preview.base_width,
        preview.base_height,
        quarter_turns_ccw,
        None,
        false,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let analysis_sdr_linear_p3 = SceneLinearRgb {
        width: analysis_w as usize,
        height: analysis_h as usize,
        samples: analysis_samples,
    };

    generate_and_assemble(heif, styles_heif, &analysis_sdr_linear_p3, &obs)
}

#[allow(dead_code)]
fn _ensure_mask_type(_: &AppleL8Mask) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Duration;
    use xdremux_engine::{
        apple_style_maker_apple_dictionary, AppleSemanticRole, AppleStyleSceneScores,
        ConversionRequest, PortableModelProfile, APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES,
    };
    use xdremux_heif::{
        attach_portable_semantic_mattes, derived_tmap_payload, extract_gain_map_hevc_resources,
        extract_style_reconstruction_resources, patch_heif_exif_maker_apple,
        primary_image_signature, validate_portable_styles_and_texture_heif, AppleSemanticMatteRole,
        STYLES_IMAGE_PROCESSING_FLAG, TEXTURE_IMAGE_PROCESSING_FLAGS,
    };

    use crate::apple_styles::{assemble_styles_graph, derive_portable_styles_state};
    use crate::PortableRuntime;

    fn write_dng_stub_helper(dir: &Path) -> PathBuf {
        let path = dir.join("fake-dng-texture-infer.py");
        let script = r#"#!/usr/bin/env python3
import hashlib, json, pathlib, sys

for line in sys.stdin:
    req = json.loads(line)
    if req.get("operation") == "infer-styles-and-texture":
        stage = pathlib.Path(req["staging_dir"])
        w = int(req["width"])
        h = int(req["height"])
        rgb = pathlib.Path(req["rgb8_path"]).read_bytes()
        assert len(rgb) == w * h * 3
        def px(x, y):
            i = (y * w + x) * 3
            return [rgb[i], rgb[i + 1], rgb[i + 2]]
        (stage / "observed-input.json").write_text(json.dumps({
            "width": w,
            "height": h,
            "tl": px(0, 0),
            "tr": px(w - 1, 0),
            "bl": px(0, h - 1),
            "br": px(w - 1, h - 1),
        }))
        mw = max(32, (w // 2) & ~1)
        mh = max(32, (h // 2) & ~1)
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
        lm = [[0.50, 0.45]] * 76
        for i in range(7):
            lm[i] = [0.42 + (i % 3) * 0.015, 0.40 + (i // 3) * 0.01]
            lm[7 + i] = [0.55 + (i % 3) * 0.015, 0.40 + (i // 3) * 0.01]
        for i in range(6):
            lm[14 + i] = [0.40 + i * 0.012, 0.36]
            lm[20 + i] = [0.53 + i * 0.012, 0.36]
        for i in range(14):
            lm[26 + i] = [0.45 + (i % 7) * 0.015, 0.55 + (i // 7) * 0.025]
        for i in range(6):
            lm[40 + i] = [0.47 + (i % 3) * 0.02, 0.56 + (i // 3) * 0.015]
        for i in range(13):
            lm[46 + i] = [0.48 + (i % 3) * 0.02, 0.43 + (i // 3) * 0.02]
        for i in range(17):
            lm[59 + i] = [0.38 + i * 0.015, 0.60 - abs(i - 8) * 0.01]
        print(json.dumps({
            "schema_version": 1, "ok": True,
            "styles_and_texture": {
                "manifest_sha256": "d" * 64,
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

    fn encode_quadrant_preview_jpeg(width: u16, height: u16) -> Vec<u8> {
        let w = usize::from(width);
        let h = usize::from(height);
        let mut pixels = vec![0_u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let rgb = match (x < w / 2, y < h / 2) {
                    (true, true) => [240, 20, 20],    // top-left: red
                    (false, true) => [20, 240, 20],   // top-right: green
                    (true, false) => [20, 20, 240],   // bottom-left: blue
                    (false, false) => [240, 240, 20], // bottom-right: yellow
                };
                let i = (y * w + x) * 3;
                pixels[i..i + 3].copy_from_slice(&rgb);
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 98)
            .encode(&pixels, width, height, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        jpeg
    }

    fn build_dng_like_styles_v1_heif(runtime: &PortableRuntime) -> Vec<u8> {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic");
        let source = fs::read(fixture).unwrap();
        let converted = runtime
            .convert_proxdr_bytes(&source, ConversionRequest::default(), |_| {})
            .unwrap()
            .bytes;
        let scan = xdremux_format::isobmff::scan_top_level_boxes(&converted).unwrap();
        let hdr_base = if scan.trailing_range.is_empty() {
            converted
        } else {
            converted[..scan.trailing_range.start].to_vec()
        };
        let geom = xdremux_heif::primary_coded_geometry(&hdr_base).unwrap();
        let (disp_w, disp_h) = if geom.quarter_turns_ccw & 1 == 1 {
            (geom.height, geom.width)
        } else {
            (geom.width, geom.height)
        };
        let (mw, mh) = ((disp_w / 4).max(32) & !1, (disp_h / 4).max(32) & !1);
        let mut styles_masks = BTreeMap::new();
        for (role, val) in [
            (AppleSemanticRole::Person, 230_u8),
            (AppleSemanticRole::Skin, 190_u8),
            (AppleSemanticRole::Sky, 60_u8),
        ] {
            styles_masks.insert(
                role,
                AppleL8Mask::new(mw, mh, vec![val; (mw * mh) as usize]).unwrap(),
            );
        }
        let state = derive_portable_styles_state(
            &hdr_base,
            &styles_masks,
            AppleStyleSceneScores {
                food: 0.0,
                sunset: 0.0,
                indoor: 0.0,
                outdoor: 0.25,
            },
        )
        .unwrap();
        let linear_thumbnail = runtime
            .heif
            .encode_main10_linear_thumbnail(
                state.thumbnail_width,
                state.thumbnail_height,
                &state.thumbnail_codes,
                85,
            )
            .unwrap();
        let mut encoded_mattes = Vec::new();
        for role in APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES {
            let mask = styles_masks.get(&role).unwrap();
            let raster = Raster8::new(
                mask.width,
                mask.height,
                mask.width as usize,
                RasterPixelFormat::Mono8,
                mask.pixels.clone(),
            )
            .unwrap();
            let carrier = runtime.heif.encode_lossless_matte_heif(&raster).unwrap();
            let heif_role = match role {
                AppleSemanticRole::Person => AppleSemanticMatteRole::PortraitEffects,
                AppleSemanticRole::Skin => AppleSemanticMatteRole::Skin,
                AppleSemanticRole::Sky => AppleSemanticMatteRole::Sky,
                _ => unreachable!(),
            };
            encoded_mattes.push((heif_role, carrier));
        }
        let matte_refs: Vec<(AppleSemanticMatteRole, &[u8])> = encoded_mattes
            .iter()
            .map(|(role, bytes)| (*role, bytes.as_slice()))
            .collect();
        let semantic_base = attach_portable_semantic_mattes(&hdr_base, &matte_refs)
            .unwrap()
            .bytes;
        let styles_v1 = assemble_styles_graph(
            &semantic_base,
            state.geometry,
            &state.property_list,
            &linear_thumbnail,
        )
        .unwrap();
        let expected_tag84 = apple_style_maker_apple_dictionary().remove("84").unwrap();
        patch_heif_exif_maker_apple(
            &styles_v1,
            Some(&expected_tag84),
            Some(STYLES_IMAGE_PROCESSING_FLAG),
        )
        .unwrap()
    }

    #[test]
    fn dng_preview_portable_texture_generates_and_validates_for_exif_1_and_6() {
        let dir = tempfile::tempdir().unwrap();
        let helper = write_dng_stub_helper(dir.path());
        let runtime = PortableRuntime::new();
        let styles_v1 = build_dng_like_styles_v1_heif(&runtime);
        let expected_tag84 = apple_style_maker_apple_dictionary().remove("84").unwrap();
        let before_resources = extract_style_reconstruction_resources(&styles_v1).unwrap();
        let before_primary = primary_image_signature(&styles_v1).unwrap();
        let before_tmap = derived_tmap_payload(&styles_v1).unwrap();
        let before_gain = extract_gain_map_hevc_resources(&styles_v1).unwrap();
        let preview_jpeg = encode_quadrant_preview_jpeg(64, 48);
        let linear_base = vec![[0.35_f32, 0.28_f32, 0.22_f32]; 72 * 54];

        for orientation in [1_u8, 6_u8] {
            let stage = dir.path().join(format!("orient-{orientation}"));
            fs::create_dir(&stage).unwrap();
            let preview_input = DngPreviewTextureInput {
                primary_jpeg: &preview_jpeg,
                expected_width: 64,
                expected_height: 48,
                orientation,
                coded_linear_p3_base: &linear_base,
                base_width: 72,
                base_height: 54,
            };
            let infer_config = PortableInferConfig {
                executable: helper.clone(),
                models_dir: dir.path().to_path_buf(),
                profile: PortableModelProfile::Standard,
                allow_research_models: false,
                timeout: Duration::from_secs(60),
            };
            let (textured, person_count) = generate_and_assemble_for_dng_preview(
                &runtime.heif,
                &styles_v1,
                &preview_input,
                &infer_config,
                &stage,
            )
            .unwrap_or_else(|e| panic!("orientation {orientation} failed: {e}"));
            assert_eq!(person_count, 1);

            let observed: serde_json::Value = serde_json::from_slice(
                &fs::read(stage.join("texture-portable/observed-input.json")).unwrap(),
            )
            .unwrap();
            if orientation == 1 {
                assert_eq!(observed["width"], 64);
                assert_eq!(observed["height"], 48);
                assert!(observed["tl"][0].as_u64().unwrap() > 180); // red stays TL
                assert!(observed["tr"][1].as_u64().unwrap() > 180); // green stays TR
                assert!(observed["bl"][2].as_u64().unwrap() > 180); // blue stays BL
            } else {
                // EXIF 6 rotates 90 degrees clockwise: coded BL (blue) -> TL, coded TL (red) -> TR.
                assert_eq!(observed["width"], 48);
                assert_eq!(observed["height"], 64);
                assert!(observed["tl"][2].as_u64().unwrap() > 180); // blue moved to TL
                assert!(observed["tr"][0].as_u64().unwrap() > 180); // red moved to TR
                assert!(observed["br"][1].as_u64().unwrap() > 180); // green moved to BR
            }

            let facts =
                validate_portable_styles_and_texture_heif(&textured, &expected_tag84).unwrap();
            assert!(facts.has_styles_metadata);
            assert!(facts.has_texture_metadata);
            assert!(facts.texture_aux_count >= 12);
            assert_eq!(
                facts.maker_apple.image_processing_flags.unwrap_or(0)
                    & TEXTURE_IMAGE_PROCESSING_FLAGS,
                TEXTURE_IMAGE_PROCESSING_FLAGS
            );

            // Original primary, HDR Gain Map, and Styles V1 resources must remain untouched.
            assert_eq!(primary_image_signature(&textured).unwrap(), before_primary);
            assert_eq!(derived_tmap_payload(&textured).unwrap(), before_tmap);
            assert_eq!(
                extract_gain_map_hevc_resources(&textured).unwrap(),
                before_gain
            );
            let after_resources = extract_style_reconstruction_resources(&textured).unwrap();
            assert_eq!(after_resources.metadata, before_resources.metadata);
            assert_eq!(
                runtime
                    .heif
                    .extract_primary_hevc_resource(&after_resources.linear_thumbnail_heif)
                    .unwrap(),
                runtime
                    .heif
                    .extract_primary_hevc_resource(&before_resources.linear_thumbnail_heif)
                    .unwrap()
            );
            assert_eq!(
                runtime
                    .heif
                    .extract_primary_hevc_resource(&after_resources.delta_map_heif)
                    .unwrap(),
                runtime
                    .heif
                    .extract_primary_hevc_resource(&before_resources.delta_map_heif)
                    .unwrap()
            );

            #[cfg(target_os = "macos")]
            {
                let adapter = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../.build/debug/xdremux-apple-adapter");
                if adapter.is_file() {
                    let out = stage.join("dng-portable-texture.heic");
                    fs::write(&out, &textured).unwrap();
                    crate::validate_apple_styles_file(&adapter, &out)
                        .expect("macOS native ImageIO + Texture readback must accept DNG portable Texture HEIC");
                }
            }
        }
    }

    #[test]
    fn dng_preview_portable_texture_rejects_bad_orientation_and_geometry_before_helper() {
        let dir = tempfile::tempdir().unwrap();
        let preview_jpeg = encode_quadrant_preview_jpeg(64, 48);
        let linear_base = vec![[0.25_f32; 3]; 72 * 54];
        let infer_config = PortableInferConfig {
            executable: dir.path().join("nonexistent-infer-helper"),
            models_dir: dir.path().to_path_buf(),
            profile: PortableModelProfile::Standard,
            allow_research_models: false,
            timeout: Duration::from_secs(5),
        };
        let heif = LibHeifProvider::new();

        let bad_orient_stage = dir.path().join("bad-orient");
        fs::create_dir(&bad_orient_stage).unwrap();
        let err = generate_and_assemble_for_dng_preview(
            &heif,
            b"unused",
            &DngPreviewTextureInput {
                primary_jpeg: &preview_jpeg,
                expected_width: 64,
                expected_height: 48,
                orientation: 3,
                coded_linear_p3_base: &linear_base,
                base_width: 72,
                base_height: 54,
            },
            &infer_config,
            &bad_orient_stage,
        )
        .unwrap_err();
        assert!(err.to_string().contains("orientation"), "{err}");

        let bad_geom_stage = dir.path().join("bad-geom");
        fs::create_dir(&bad_geom_stage).unwrap();
        let err = generate_and_assemble_for_dng_preview(
            &heif,
            b"unused",
            &DngPreviewTextureInput {
                primary_jpeg: &preview_jpeg,
                expected_width: 128,
                expected_height: 96,
                orientation: 1,
                coded_linear_p3_base: &linear_base,
                base_width: 72,
                base_height: 54,
            },
            &infer_config,
            &bad_geom_stage,
        )
        .unwrap_err();
        assert!(err.to_string().contains("disagree with expected"), "{err}");
    }
}
