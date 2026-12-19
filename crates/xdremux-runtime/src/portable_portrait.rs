//! Cross-platform Apple Portrait pipeline (Windows / Linux / macOS, zero Apple SPI).
//!
//! Supports both:
//! 1. **OPPO Portrait HEIC** (`src.image` + zstd `rear.depth`): preserves the
//!    source's unblurred base, HDR Gain Map, captured depth/disparity, and
//!    producer focus/priors while inferring the 5 semantic mattes via
//!    `xdremux-infer`.
//! 2. **Arbitrary ordinary still photos** (ProXDR HEIC, ISO HDR HEIC, Ultra HDR
//!    JPEG, pure SDR HEIC, pure SDR JPEG): preserves HDR Gain Map when present,
//!    never fabricates HDR for pure SDR inputs, infers metric depth + 5
//!    semantic mattes + face boxes via `xdremux-infer`, selects focus via the
//!    5-tier deterministic policy, and validates the assembled HEIC purely in
//!    Rust before atomic publication.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use xdremux_codec::{
    orient_heif_l8, orient_heif_rgb8, JpegRasterDecodeRequest, LibHeifProvider,
    PrimaryHeifEncodeRequest, Raster8, RasterPixelFormat,
};
use xdremux_container::extract_oppo_portrait_source;
use xdremux_engine::{
    build_apple_portrait_disparity_payload, build_apple_portrait_rendering_parameters,
    build_inferred_apple_portrait_disparity, derive_apple_portrait_camera_calibration,
    derive_inferred_portrait_camera_calibration, fuse_apple_portrait_hair_mask,
    fuse_apple_portrait_person_mask, resolve_apple_portrait_base_orientation,
    select_single_photo_focus_region, transform_apple_portrait_focus_region, AppleL8Mask,
    ApplePortraitCaptureFacts, ApplePortraitDisparity, ApplePortraitImageGeometry,
    ApplePortraitNormalizedFocusRegion, ConversionRequest, PortraitDepthSource,
    PortraitFocusSource, RasterDecoder, VerificationEvidenceClass,
};
use xdremux_format::{
    heif_exif_tiff, jpeg_exif_tiff, jpeg_image_end, probe_jpeg_frame_profile, Orientation,
};
use xdremux_heif::{
    attach_portable_focus_xmp, attach_portable_portrait_disparity, attach_portable_semantic_mattes,
    primary_coded_geometry, primary_image_item_id, validate_gain_map_semantics,
    validate_portable_portrait_heif, AppleSemanticMatteRole, PrimaryCodedGeometry,
};
use xdremux_metadata::{
    make_apple_portrait_focus_xmp, parse_ultrahdr_gain_map_metadata, probe_exif_camera_facts,
    ExifCameraFacts, ExifSubjectArea,
};

use crate::infer_client::{PortableInferClient, PortableInferConfig};
use crate::live_photo::{assemble_jpeg_gain_map, primary_jpeg_icc, ValidatedGainJpeg};
use crate::oppo_portrait::{
    add_focus_to_generated_hdr_xmp, decode_oppo_portrait_depth, nonempty_string, positive,
    prepare_disparity_storage, private_gain_map_headroom, producer_focus_and_disparity,
    resolve_simulated_aperture, split_portrait_source_image,
};
use crate::{publication_parent, AtomicFilePublisher, PortableRuntime, Result, RuntimeError};

const PORTRAIT_MATTE_MAX_SIZE: u32 = 2016;
const INFERRED_DISPARITY_MAX_SIZE: u32 = 768;
const DEFAULT_SINGLE_PHOTO_APERTURE: f64 = 2.0;

#[derive(Debug, Clone)]
pub struct PortablePortraitOptions {
    pub infer: PortableInferConfig,
    /// Optional explicit focus point `(x, y)` in upright display coordinates `[0, 1]`.
    pub focus_point: Option<(f64, f64)>,
    /// Optional explicit simulated aperture `f`-number in `[1.0, 32.0]`.
    pub simulated_aperture: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortablePortraitFileReceipt {
    pub output: PathBuf,
    pub depth_source: PortraitDepthSource,
    pub focus_source: PortraitFocusSource,
    pub has_hdr_gain_map: bool,
    pub evidence_class: VerificationEvidenceClass,
    pub manifest_sha256: String,
    pub execution_provider: String,
}

impl PortableRuntime {
    /// Convert an OPPO Portrait HEIC or any ordinary still photo (HDR or pure
    /// SDR HEIC/JPEG) into an Apple Portrait HEIC purely cross-platform using
    /// `xdremux-infer` and pure-Rust HEIF assembly + structural validation.
    pub fn convert_portable_portrait_file(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        options: &PortablePortraitOptions,
    ) -> Result<PortablePortraitFileReceipt> {
        convert_file(self, source, output.as_ref(), options)
    }
}

pub(crate) fn convert_file(
    runtime: &PortableRuntime,
    source: &[u8],
    output: &Path,
    options: &PortablePortraitOptions,
) -> Result<PortablePortraitFileReceipt> {
    if let Some(aperture) = options.simulated_aperture {
        if !aperture.is_finite() || !(1.0..=32.0).contains(&aperture) {
            return Err(RuntimeError::new(
                "portable Portrait options",
                "simulated aperture must be finite and between 1.0 and 32.0",
            ));
        }
    }
    if let Some((x, y)) = options.focus_point {
        if !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
        {
            return Err(RuntimeError::new(
                "portable Portrait options",
                "focus point coordinates must be finite and within [0.0, 1.0]",
            ));
        }
    }

    let parent = publication_parent(output);
    if !parent.is_dir() {
        return Err(RuntimeError::new(
            "portable Portrait publication",
            format!("output parent is not a directory: {}", parent.display()),
        ));
    }
    let staging = tempfile::Builder::new()
        .prefix(".xdremux-portable-portrait-")
        .tempdir_in(parent)
        .map_err(|error| RuntimeError::external("portable Portrait staging", error))?;

    let client = PortableInferClient::new(options.infer.clone());
    let assembled = if extract_oppo_portrait_source(source).is_ok() {
        convert_oppo_portrait(runtime, &client, source, options, staging.path())?
    } else {
        convert_single_photo_portrait(runtime, &client, source, options, staging.path())?
    };

    let validated = validate_portable_portrait_heif(&assembled.bytes).map_err(|error| {
        RuntimeError::external("portable Portrait structural validation", error)
    })?;
    if validated.has_hdr_gain_map != assembled.has_hdr_gain_map {
        return Err(RuntimeError::new(
            "portable Portrait structural validation",
            format!(
                "validated HDR Gain Map state ({}) does not match expected source state ({})",
                validated.has_hdr_gain_map, assembled.has_hdr_gain_map
            ),
        ));
    }

    let mut publisher = AtomicFilePublisher::new(output.to_path_buf());
    let published = publisher.publish_bytes(assembled.bytes)?;
    Ok(PortablePortraitFileReceipt {
        output: published,
        depth_source: assembled.depth_source,
        focus_source: assembled.focus_source,
        has_hdr_gain_map: assembled.has_hdr_gain_map,
        evidence_class: VerificationEvidenceClass::PortableStructural,
        manifest_sha256: assembled.manifest_sha256,
        execution_provider: assembled.execution_provider,
    })
}

struct AssembledPortrait {
    bytes: Vec<u8>,
    depth_source: PortraitDepthSource,
    focus_source: PortraitFocusSource,
    has_hdr_gain_map: bool,
    manifest_sha256: String,
    execution_provider: String,
}

struct PreparedOppo {
    carrier: Vec<u8>,
    raster: Raster8,
    base_orientation: u8,
    depth: xdremux_container::OppoPortraitDepth,
    disparity_payload: xdremux_engine::AppleAuxiliaryPayload,
    focus_source: PortraitFocusSource,
}

// Keep geometry, the focus rectangle, calibrated disparity and gain map
// identical between the captured-only and five-matte paths.
fn prepare_oppo(
    runtime: &PortableRuntime,
    source_bytes: &[u8],
    options: Option<&PortablePortraitOptions>,
) -> Result<PreparedOppo> {
    const CONTEXT: &str = "portable OPPO Portrait";
    let source = extract_oppo_portrait_source(source_bytes)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let split = split_portrait_source_image(&source.source_image)?;
    let depth = decode_oppo_portrait_depth(&source.compressed_depth)?;

    let input_tiff =
        heif_exif_tiff(source_bytes).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let base_tiff =
        jpeg_exif_tiff(&split.base_jpeg).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let input_exif = probe_optional_exif(input_tiff.as_deref())?;
    let base_exif = probe_optional_exif(base_tiff.as_deref())?;

    let input_geometry = primary_coded_geometry(source_bytes)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let input_orientation = display_exif_orientation(input_geometry) as u8;
    let base_orientation = resolve_apple_portrait_base_orientation(
        Some(ApplePortraitImageGeometry {
            width: input_geometry.width,
            height: input_geometry.height,
            orientation: Some(input_orientation),
        }),
        ApplePortraitImageGeometry {
            width: split.base_width,
            height: split.base_height,
            orientation: base_exif.orientation,
        },
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let (mut region, mut focus, disparity) =
        producer_focus_and_disparity(&source.config, &depth, split.base_width, split.base_height)?;
    let focus_source = if let Some((fx, fy)) = options.and_then(|o| o.focus_point) {
        let storage_region = transform_apple_portrait_focus_region(
            ApplePortraitNormalizedFocusRegion {
                x: fx,
                y: fy,
                width: 0.12,
                height: 0.12,
            },
            base_orientation,
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        region = xdremux_container::OppoPortraitFocusRegion {
            x: storage_region.x,
            y: storage_region.y,
            width: storage_region.width,
            height: storage_region.height,
        };
        focus = xdremux_container::select_oppo_portrait_focus(
            &depth,
            &source.config,
            split.base_width,
            split.base_height,
            region,
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        PortraitFocusSource::ExplicitPoint
    } else {
        PortraitFocusSource::SourceSubjectArea
    };

    let calibration = derive_apple_portrait_camera_calibration(&ApplePortraitCaptureFacts {
        physical_focal_length_mm: positive(input_exif.focal_length_mm, base_exif.focal_length_mm)
            .ok_or_else(|| {
            RuntimeError::new(CONTEXT, "EXIF FocalLength is required")
        })?,
        equivalent_focal_length_mm: positive(
            input_exif.focal_length_35mm,
            base_exif.focal_length_35mm,
        )
        .ok_or_else(|| RuntimeError::new(CONTEXT, "EXIF FocalLengthIn35mmFilm is required"))?,
        digital_zoom_ratio: positive(input_exif.digital_zoom_ratio, base_exif.digital_zoom_ratio),
        lens_model: nonempty_string(
            input_exif.lens_model.as_deref(),
            base_exif.lens_model.as_deref(),
        ),
        base_width: split.base_width,
        base_height: split.base_height,
    })
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let focus_disparity = disparity
        .focus_disparity(focus.selected_rank, depth.header.disparity_exponentiation)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let rendering = build_apple_portrait_rendering_parameters(
        calibration.profile,
        focus_disparity,
        f64::from(disparity.near - disparity.far),
        private_gain_map_headroom(source.private_gain_map_info.as_deref())?,
        source.config.aec_lux_index.map(f64::from),
        depth.header.near_object_detected,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let aperture = options
        .and_then(|o| o.simulated_aperture)
        .unwrap_or_else(|| {
            resolve_simulated_aperture(
                source.config.version,
                source.config.current_f_number,
                input_exif.f_number,
                base_exif.f_number,
            )
        });

    let disparity_payload = build_apple_portrait_disparity_payload(
        disparity,
        base_orientation,
        &calibration,
        &rendering,
        aperture,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let focus_xmp = make_apple_portrait_focus_xmp(
        split.base_width,
        split.base_height,
        region.x,
        region.y,
        region.width,
        region.height,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let gain = ValidatedGainJpeg {
        bytes: &split.gain_map_jpeg,
        metadata: parse_ultrahdr_gain_map_metadata(&split.gain_map_jpeg)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?
            .ok_or_else(|| RuntimeError::new(CONTEXT, "source gain JPEG has no HDR metadata"))?,
    };
    let raster = runtime
        .jpeg
        .decode_raster(&JpegRasterDecodeRequest {
            data: split.base_jpeg.clone(),
            format: RasterPixelFormat::Rgb8,
        })
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    if (raster.width, raster.height) != (split.base_width, split.base_height) {
        return Err(RuntimeError::new(CONTEXT, "decoded base geometry changed"));
    }

    // Encode unblurred base HEIC + ISO Gain Map + Focus XMP.
    let icc = primary_jpeg_icc(&split.base_jpeg, gain.metadata.uses_iso_colorimetry)?;
    let mut request = PrimaryHeifEncodeRequest::live_photo(raster, icc);
    if let Some(tiff) = input_tiff.or(base_tiff) {
        request = request.with_exif_tiff(tiff);
    }
    let orientation = Orientation::from_exif(u16::from(base_orientation))
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let base_heif = runtime
        .heif
        .encode_oriented_primary_heif(&request, orientation)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let carrier = assemble_jpeg_gain_map(&runtime.jpeg, &runtime.heif, &base_heif, &gain, |hdr| {
        add_focus_to_generated_hdr_xmp(hdr, &focus_xmp)
    })?;

    Ok(PreparedOppo {
        carrier,
        raster: request.raster,
        base_orientation,
        depth,
        disparity_payload,
        focus_source,
    })
}

impl PortableRuntime {
    /// Preserve producer focus, disparity, and only the captured semantic planes.
    /// No inference client or Apple helper is constructed.
    pub fn convert_portable_oppo_portrait_file(
        &self,
        source: &[u8],
        output: &Path,
    ) -> Result<PathBuf> {
        const CONTEXT: &str = "portable OPPO Portrait";
        crate::check_new_output(output, "heic")?;
        let PreparedOppo {
            carrier,
            raster,
            depth,
            disparity_payload,
            ..
        } = prepare_oppo(self, source, None)?;
        let (w, h) = (raster.width / 2, raster.height / 2);
        drop(raster);
        let mut masks = Vec::new();
        for (role, plane) in [
            (AppleSemanticMatteRole::PortraitEffects, depth.portrait),
            (AppleSemanticMatteRole::Hair, depth.hair),
        ] {
            let Some(pixels) = plane else { continue };
            let mask = AppleL8Mask::new(depth.header.width, depth.header.height, pixels)
                .map_err(|error| RuntimeError::external(CONTEXT, error))?;
            // All planes are coded in the unblurred JPEG's coordinates. The
            // carrier applies its display transform once to the whole image.
            if mask.pixels.iter().any(|&v| v != 0) {
                let mask = resize_l8_bilinear(&mask, w, h)?;
                if mask.has_credible_foreground() {
                    masks.push((role, mask));
                }
            }
        }
        let has = |role| masks.iter().any(|(actual, _)| *actual == role);
        let refs = masks
            .iter()
            .map(|(role, mask)| (*role, mask))
            .collect::<Vec<_>>();
        let bytes =
            attach_portrait_auxiliaries(&self.heif, &carrier, &disparity_payload, None, &refs)?;
        xdremux_heif::validate_portable_oppo_portrait_heif(
            &bytes,
            has(AppleSemanticMatteRole::PortraitEffects),
            has(AppleSemanticMatteRole::Hair),
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        crate::publish_new_bytes(output, &bytes)
    }
}

fn convert_oppo_portrait(
    runtime: &PortableRuntime,
    client: &PortableInferClient,
    source_bytes: &[u8],
    options: &PortablePortraitOptions,
    staging: &Path,
) -> Result<AssembledPortrait> {
    const CONTEXT: &str = "portable OPPO Portrait";
    let PreparedOppo {
        carrier,
        raster,
        base_orientation,
        depth,
        disparity_payload,
        focus_source,
    } = prepare_oppo(runtime, source_bytes, Some(options))?;
    // Orient base RGB into upright display coordinates for portable model inference.
    let (turns, mirror_axis, mirror_first) = exif_orientation_to_heif(base_orientation)?;
    let (display_w, display_h, display_rgb) = orient_heif_rgb8(
        &raster.data,
        raster.width,
        raster.height,
        turns,
        mirror_axis,
        mirror_first,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let rgb_path = staging.join("portrait-input.rgb");
    fs::write(&rgb_path, &display_rgb)
        .map_err(|error| RuntimeError::external("portable Portrait RGB staging", error))?;
    let obs = client.infer_portrait(&rgb_path, display_w, display_h, false, staging)?;

    let (matte_w, matte_h) = portrait_matte_dimensions(display_w, display_h)?;
    let person_inferred = extract_and_resize_mask(&obs.masks, "person", matte_w, matte_h)?;
    let skin_inferred = extract_and_resize_mask(&obs.masks, "skin", matte_w, matte_h)?;
    let hair_inferred = extract_and_resize_mask(&obs.masks, "hair", matte_w, matte_h)?;
    let teeth_inferred = extract_and_resize_mask(&obs.masks, "teeth", matte_w, matte_h)?;
    let glasses_inferred = extract_and_resize_mask(&obs.masks, "glasses", matte_w, matte_h)?;

    let subject_prior = depth
        .portrait
        .as_ref()
        .filter(|plane| plane.iter().any(|&v| v != 0))
        .map(|plane| {
            orient_and_resize_l8(
                plane,
                depth.header.width,
                depth.header.height,
                turns,
                mirror_axis,
                mirror_first,
                matte_w,
                matte_h,
            )
        })
        .transpose()?;
    let hair_prior = depth
        .hair
        .as_ref()
        .filter(|plane| plane.iter().any(|&v| v != 0))
        .map(|plane| {
            orient_and_resize_l8(
                plane,
                depth.header.width,
                depth.header.height,
                turns,
                mirror_axis,
                mirror_first,
                matte_w,
                matte_h,
            )
        })
        .transpose()?;

    let person_fused = fuse_apple_portrait_person_mask(&person_inferred, subject_prior.as_ref())
        .map_err(|error| RuntimeError::external("portable Portrait person fusion", error))?
        .mask;
    let hair_fused =
        fuse_apple_portrait_hair_mask(&hair_inferred, hair_prior.as_ref(), &person_fused)
            .map_err(|error| RuntimeError::external("portable Portrait hair fusion", error))?
            .mask;

    let final_bytes = attach_portrait_auxiliaries(
        &runtime.heif,
        &carrier,
        &disparity_payload,
        None,
        &[
            (AppleSemanticMatteRole::PortraitEffects, &person_fused),
            (AppleSemanticMatteRole::Skin, &skin_inferred),
            (AppleSemanticMatteRole::Hair, &hair_fused),
            (AppleSemanticMatteRole::Teeth, &teeth_inferred),
            (AppleSemanticMatteRole::Glasses, &glasses_inferred),
        ],
    )?;

    Ok(AssembledPortrait {
        bytes: final_bytes,
        depth_source: PortraitDepthSource::CapturedOppo,
        focus_source,
        has_hdr_gain_map: true,
        manifest_sha256: obs.manifest_sha256,
        execution_provider: obs.execution_provider,
    })
}

struct PreparedSinglePhotoCarrier {
    bytes: Vec<u8>,
    has_hdr_gain_map: bool,
    gain_map_headroom: f64,
    /// When the carrier was freshly assembled from a JPEG, we can carry its
    /// decoded RGB8 directly instead of re-decoding the newly encoded HEIC.
    coded_rgb8: Option<Raster8>,
}

fn prepare_single_photo_carrier(
    runtime: &PortableRuntime,
    source: &[u8],
) -> Result<PreparedSinglePhotoCarrier> {
    const CONTEXT: &str = "portable single-photo Portrait carrier";
    // 1. ProXDR HEIC -> canonical ISO HDR HEIC (preserves HDR Gain Map).
    if runtime.analyze_proxdr(source).is_ok() {
        let converted = runtime
            .convert_proxdr_bytes(source, ConversionRequest::default(), |_| {})?
            .bytes;
        let sem = validate_gain_map_semantics(&converted)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        return Ok(PreparedSinglePhotoCarrier {
            bytes: converted,
            has_hdr_gain_map: true,
            gain_map_headroom: gain_map_headroom_from_metadata(&sem.metadata),
            coded_rgb8: None,
        });
    }

    // 2. Existing ISO HDR HEIC -> keep byte-for-byte base & Gain Map.
    if let Ok(sem) = validate_gain_map_semantics(source) {
        return Ok(PreparedSinglePhotoCarrier {
            bytes: source.to_vec(),
            has_hdr_gain_map: true,
            gain_map_headroom: gain_map_headroom_from_metadata(&sem.metadata),
            coded_rgb8: None,
        });
    }

    // 3. JPEG (Ultra HDR JPEG or pure SDR JPEG).
    if source.starts_with(&[0xff, 0xd8]) {
        let primary_end = jpeg_image_end(source, 0)
            .map_err(|error| RuntimeError::external("Portrait JPEG primary boundary", error))?;
        let primary = &source[..primary_end];
        let gain_jpeg = find_standalone_ultrahdr_gain_jpeg(source, primary_end)?;

        let primary_profile = probe_jpeg_frame_profile(primary)
            .map_err(|error| RuntimeError::external("Portrait JPEG profile", error))?;
        let raster = runtime
            .jpeg
            .decode_raster(&JpegRasterDecodeRequest {
                data: primary.to_vec(),
                format: RasterPixelFormat::Rgb8,
            })
            .map_err(|error| RuntimeError::external("Portrait JPEG decode", error))?;
        if (raster.width, raster.height)
            != (
                u32::from(primary_profile.width),
                u32::from(primary_profile.height),
            )
        {
            return Err(RuntimeError::new(
                CONTEXT,
                "decoded JPEG dimensions do not match SOF",
            ));
        }

        let exif_tiff = jpeg_exif_tiff(primary)
            .map_err(|error| RuntimeError::external("Portrait JPEG EXIF", error))?;
        let exif_facts = probe_optional_exif(exif_tiff.as_deref())?;
        let orientation_code = exif_facts.orientation.unwrap_or(1);
        let orientation = Orientation::from_exif(u16::from(orientation_code))
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let icc = primary_jpeg_icc(
            primary,
            gain_jpeg
                .as_ref()
                .is_some_and(|g| g.metadata.uses_iso_colorimetry),
        )?;
        let mut req = PrimaryHeifEncodeRequest::live_photo(raster.clone(), icc);
        if let Some(tiff) = exif_tiff {
            req = req.with_exif_tiff(tiff);
        }
        let base_heif = runtime
            .heif
            .encode_oriented_primary_heif(&req, orientation)
            .map_err(|error| RuntimeError::external("Portrait JPEG->HEIC encode", error))?;

        if let Some(gain) = gain_jpeg {
            let headroom = gain_map_headroom_from_metadata(&gain.metadata);
            let hdr_heif =
                assemble_jpeg_gain_map(&runtime.jpeg, &runtime.heif, &base_heif, &gain, Ok)?;
            return Ok(PreparedSinglePhotoCarrier {
                bytes: hdr_heif,
                has_hdr_gain_map: true,
                gain_map_headroom: headroom,
                coded_rgb8: Some(raster),
            });
        }
        // Pure SDR JPEG: NEVER fabricate HDR Gain Map.
        return Ok(PreparedSinglePhotoCarrier {
            bytes: base_heif,
            has_hdr_gain_map: false,
            gain_map_headroom: 0.0,
            coded_rgb8: Some(raster),
        });
    }

    // 4. Pure SDR HEIC: validate geometry, keep pure SDR without fabricating HDR.
    let _ = primary_coded_geometry(source).map_err(|error| {
        RuntimeError::external(
            "portable Portrait input (expected HEIC/HEIF or JPEG photo)",
            error,
        )
    })?;
    Ok(PreparedSinglePhotoCarrier {
        bytes: source.to_vec(),
        has_hdr_gain_map: false,
        gain_map_headroom: 0.0,
        coded_rgb8: None,
    })
}

fn convert_single_photo_portrait(
    runtime: &PortableRuntime,
    client: &PortableInferClient,
    source: &[u8],
    options: &PortablePortraitOptions,
    staging: &Path,
) -> Result<AssembledPortrait> {
    const CONTEXT: &str = "portable single-photo Portrait";
    let carrier = prepare_single_photo_carrier(runtime, source)?;
    let geometry = primary_coded_geometry(&carrier.bytes)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let base_orientation = display_exif_orientation(geometry) as u8;

    let coded_raster = match carrier.coded_rgb8 {
        Some(raster) if (raster.width, raster.height) == (geometry.width, geometry.height) => {
            raster
        }
        _ => {
            let primary_id = primary_image_item_id(&carrier.bytes)
                .map_err(|error| RuntimeError::external(CONTEXT, error))?;
            runtime
                .heif
                .decode_item_raster(&carrier.bytes, primary_id, RasterPixelFormat::Rgb8)
                .map_err(|error| RuntimeError::external("Portrait primary HEIF decode", error))?
        }
    };
    let tight_coded_rgb = tighten_rgb8_raster(&coded_raster)?;

    let (display_w, display_h, display_rgb) = orient_heif_rgb8(
        &tight_coded_rgb,
        coded_raster.width,
        coded_raster.height,
        geometry.quarter_turns_ccw,
        geometry.mirror_axis,
        geometry.mirror_before_rotation,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let rgb_path = staging.join("portrait-input.rgb");
    fs::write(&rgb_path, &display_rgb)
        .map_err(|error| RuntimeError::external("portable Portrait RGB staging", error))?;
    let obs = client.infer_portrait(&rgb_path, display_w, display_h, true, staging)?;

    let metric_depth = obs.metric_depth.ok_or_else(|| {
        RuntimeError::new(
            CONTEXT,
            "xdremux-infer did not return required metric depth for single-photo Portrait",
        )
    })?;

    let (matte_w, matte_h) = portrait_matte_dimensions(display_w, display_h)?;
    let person_mask = extract_and_resize_mask(&obs.masks, "person", matte_w, matte_h)?;
    let skin_mask = extract_and_resize_mask(&obs.masks, "skin", matte_w, matte_h)?;
    let hair_mask = extract_and_resize_mask(&obs.masks, "hair", matte_w, matte_h)?;
    let teeth_mask = extract_and_resize_mask(&obs.masks, "teeth", matte_w, matte_h)?;
    let glasses_mask = extract_and_resize_mask(&obs.masks, "glasses", matte_w, matte_h)?;

    let exif_tiff =
        heif_exif_tiff(&carrier.bytes).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let exif_facts = probe_optional_exif(exif_tiff.as_deref())?;
    let exif_subject_region = exif_subject_area_to_display_region(&exif_facts, geometry);

    let face_boxes: Vec<(f64, f64, f64, f64)> = obs
        .faces
        .iter()
        .map(|f| {
            (
                f.face_roi.x,
                f.face_roi.y,
                f.face_roi.width,
                f.face_roi.height,
            )
        })
        .collect();
    let focus = select_single_photo_focus_region(
        options.focus_point,
        exif_subject_region,
        &face_boxes,
        Some((&person_mask.pixels, person_mask.width, person_mask.height)),
    )
    .map_err(|error| RuntimeError::external("portable Portrait focus selection", error))?;

    // Resize metric depth to exact upright display aspect ratio (capped at 768px)
    // so that after inverse orientation to coded coordinates it strictly matches
    // the primary coded aspect ratio required by HEIF disparity validation.
    let (disp_display_w, disp_display_h) =
        fit_even_dimensions(display_w, display_h, INFERRED_DISPARITY_MAX_SIZE)?;
    let resized_depth = resize_f32_bilinear(
        &metric_depth.meters,
        metric_depth.width,
        metric_depth.height,
        disp_display_w,
        disp_display_h,
    )?;
    let (display_disparity, focus_disparity) = build_inferred_apple_portrait_disparity(
        &resized_depth,
        disp_display_w,
        disp_display_h,
        focus.display_region,
    )
    .map_err(|error| RuntimeError::external("portable Portrait disparity", error))?;

    let (coded_disp_w, coded_disp_h, coded_f16_bytes) = undo_heif_f16(
        &display_disparity.pixels_le_f16,
        display_disparity.width,
        display_disparity.height,
        geometry.quarter_turns_ccw,
        geometry.mirror_axis,
        geometry.mirror_before_rotation,
    )?;
    let storage_disparity = ApplePortraitDisparity {
        width: coded_disp_w,
        height: coded_disp_h,
        far: display_disparity.far,
        near: display_disparity.near,
        pixels_le_f16: coded_f16_bytes,
    };

    let storage_focus =
        transform_apple_portrait_focus_region(focus.display_region, base_orientation)
            .map_err(|error| RuntimeError::external("portable Portrait focus transform", error))?;
    let focus_xmp = make_apple_portrait_focus_xmp(
        geometry.width,
        geometry.height,
        storage_focus.x,
        storage_focus.y,
        storage_focus.width,
        storage_focus.height,
    )
    .map_err(|error| RuntimeError::external("portable Portrait Focus XMP", error))?;

    let calibration = derive_inferred_portrait_camera_calibration(
        exif_facts.focal_length_mm,
        exif_facts.focal_length_35mm,
        exif_facts.digital_zoom_ratio,
        exif_facts.lens_model,
        geometry.width,
        geometry.height,
    )
    .map_err(|error| RuntimeError::external("portable Portrait calibration", error))?;

    let rendering = build_apple_portrait_rendering_parameters(
        calibration.profile,
        focus_disparity,
        f64::from(storage_disparity.near - storage_disparity.far),
        carrier.gain_map_headroom,
        None,
        false,
    )
    .map_err(|error| RuntimeError::external("portable Portrait REND", error))?;

    let simulated_aperture = options
        .simulated_aperture
        .or_else(|| {
            exif_facts
                .f_number
                .filter(|v| v.is_finite() && (1.0..=32.0).contains(v))
        })
        .unwrap_or(DEFAULT_SINGLE_PHOTO_APERTURE);

    let disparity_payload = build_apple_portrait_disparity_payload(
        storage_disparity,
        base_orientation,
        &calibration,
        &rendering,
        simulated_aperture,
    )
    .map_err(|error| RuntimeError::external("portable Portrait disparity payload", error))?;

    let final_bytes = attach_portrait_auxiliaries(
        &runtime.heif,
        &carrier.bytes,
        &disparity_payload,
        Some(&focus_xmp),
        &[
            (AppleSemanticMatteRole::PortraitEffects, &person_mask),
            (AppleSemanticMatteRole::Skin, &skin_mask),
            (AppleSemanticMatteRole::Hair, &hair_mask),
            (AppleSemanticMatteRole::Teeth, &teeth_mask),
            (AppleSemanticMatteRole::Glasses, &glasses_mask),
        ],
    )?;

    Ok(AssembledPortrait {
        bytes: final_bytes,
        depth_source: PortraitDepthSource::InferredMetricDepth,
        focus_source: focus.source,
        has_hdr_gain_map: carrier.has_hdr_gain_map,
        manifest_sha256: obs.manifest_sha256,
        execution_provider: obs.execution_provider,
    })
}

fn attach_portrait_auxiliaries(
    heif: &LibHeifProvider,
    carrier: &[u8],
    disparity_payload: &xdremux_engine::AppleAuxiliaryPayload,
    standalone_focus_xmp: Option<&[u8]>,
    mattes: &[(AppleSemanticMatteRole, &AppleL8Mask)],
) -> Result<Vec<u8>> {
    const CONTEXT: &str = "portable Portrait HEIF assembly";
    // Encode the available L8 semantic mattes losslessly and attach them BEFORE
    // disparity so HDR semantic graph validation sees only gain + semantic items.
    let mut encoded_mattes = Vec::with_capacity(mattes.len());
    for &(role, mask) in mattes {
        let raster = Raster8::new(
            mask.width,
            mask.height,
            mask.width as usize,
            RasterPixelFormat::Mono8,
            mask.pixels.clone(),
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let encoded = heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        encoded_mattes.push((role, encoded));
    }
    let matte_refs: Vec<(AppleSemanticMatteRole, &[u8])> = encoded_mattes
        .iter()
        .map(|(role, bytes)| (*role, bytes.as_slice()))
        .collect();
    let assembled;
    let with_mattes = if matte_refs.is_empty() {
        carrier
    } else {
        assembled = attach_portable_semantic_mattes(carrier, &matte_refs)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        &assembled.bytes
    };

    let disparity_storage = prepare_disparity_storage(disparity_payload)?;
    let disparity_heif = heif
        .encode_lossless_matte_heif(&disparity_storage.samples)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let (with_disparity, _) = attach_portable_portrait_disparity(
        with_mattes,
        &disparity_heif,
        &disparity_storage.xmp,
        disparity_storage.bounds,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    if let Some(focus_xmp) = standalone_focus_xmp {
        attach_portable_focus_xmp(&with_disparity, focus_xmp)
            .map_err(|error| RuntimeError::external(CONTEXT, error))
    } else {
        Ok(with_disparity)
    }
}

fn find_standalone_ultrahdr_gain_jpeg<'a>(
    source: &'a [u8],
    primary_end: usize,
) -> Result<Option<ValidatedGainJpeg<'a>>> {
    let mut search = primary_end;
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
            return Ok(Some(ValidatedGainJpeg {
                bytes: candidate,
                metadata,
            }));
        }
        search = start + 2;
    }
    Ok(None)
}

fn gain_map_headroom_from_metadata(meta: &xdremux_metadata::UltraHdrGainMapMetadata) -> f64 {
    if meta.hdr_capacity_max.is_finite() && meta.hdr_capacity_max > 0.0 {
        meta.hdr_capacity_max
    } else {
        meta.gain_map_max
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(0.0_f64, f64::max)
    }
}

fn probe_optional_exif(tiff: Option<&[u8]>) -> Result<ExifCameraFacts> {
    match tiff {
        Some(bytes) => probe_exif_camera_facts(bytes)
            .map_err(|error| RuntimeError::external("EXIF camera facts", error)),
        None => Ok(ExifCameraFacts::default()),
    }
}

fn exif_subject_area_to_display_region(
    exif: &ExifCameraFacts,
    geometry: PrimaryCodedGeometry,
) -> Option<ApplePortraitNormalizedFocusRegion> {
    let area = exif.subject_area?;
    let ref_w = f64::from(
        exif.pixel_x_dimension
            .filter(|&v| v > 0)
            .unwrap_or(geometry.width),
    );
    let ref_h = f64::from(
        exif.pixel_y_dimension
            .filter(|&v| v > 0)
            .unwrap_or(geometry.height),
    );
    if ref_w <= 0.0 || ref_h <= 0.0 {
        return None;
    }
    let (sx, sy, sw, sh) = match area {
        ExifSubjectArea::Point { x, y } => (f64::from(x) / ref_w, f64::from(y) / ref_h, 0.12, 0.12),
        ExifSubjectArea::Circle { x, y, diameter } => (
            f64::from(x) / ref_w,
            f64::from(y) / ref_h,
            (f64::from(diameter) / ref_w).clamp(0.04, 0.5),
            (f64::from(diameter) / ref_h).clamp(0.04, 0.5),
        ),
        ExifSubjectArea::Rectangle {
            x,
            y,
            width,
            height,
        } => (
            f64::from(x) / ref_w,
            f64::from(y) / ref_h,
            (f64::from(width) / ref_w).clamp(0.04, 0.5),
            (f64::from(height) / ref_h).clamp(0.04, 0.5),
        ),
    };
    if !(0.0..=1.0).contains(&sx) || !(0.0..=1.0).contains(&sy) {
        return None;
    }
    // Map coded-storage coordinates to upright display coordinates (exact inverse
    // of `transform_apple_portrait_focus_region`).
    let orientation = display_exif_orientation(geometry) as u8;
    let region = match orientation {
        1 => ApplePortraitNormalizedFocusRegion {
            x: sx,
            y: sy,
            width: sw,
            height: sh,
        },
        2 => ApplePortraitNormalizedFocusRegion {
            x: 1.0 - sx,
            y: sy,
            width: sw,
            height: sh,
        },
        3 => ApplePortraitNormalizedFocusRegion {
            x: 1.0 - sx,
            y: 1.0 - sy,
            width: sw,
            height: sh,
        },
        4 => ApplePortraitNormalizedFocusRegion {
            x: sx,
            y: 1.0 - sy,
            width: sw,
            height: sh,
        },
        5 => ApplePortraitNormalizedFocusRegion {
            x: sy,
            y: sx,
            width: sh,
            height: sw,
        },
        6 => ApplePortraitNormalizedFocusRegion {
            x: 1.0 - sy,
            y: sx,
            width: sh,
            height: sw,
        },
        7 => ApplePortraitNormalizedFocusRegion {
            x: 1.0 - sy,
            y: 1.0 - sx,
            width: sh,
            height: sw,
        },
        8 => ApplePortraitNormalizedFocusRegion {
            x: sy,
            y: 1.0 - sx,
            width: sh,
            height: sw,
        },
        _ => return None,
    };
    Some(region)
}

pub(crate) fn display_exif_orientation(geometry: PrimaryCodedGeometry) -> u32 {
    let rotation = usize::from(geometry.quarter_turns_ccw);
    let Some(axis) = geometry.mirror_axis else {
        return [1, 8, 3, 6][rotation];
    };
    let axis_before_rotation = if geometry.mirror_before_rotation {
        axis
    } else {
        axis ^ (rotation as u8 & 1)
    };
    [[4, 7, 2, 5], [2, 5, 4, 7]][usize::from(axis_before_rotation)][rotation]
}

pub(crate) fn exif_orientation_to_heif(orientation: u8) -> Result<(u8, Option<u8>, bool)> {
    match orientation {
        1 => Ok((0, None, false)),
        2 => Ok((0, Some(1), true)),
        3 => Ok((2, None, false)),
        4 => Ok((0, Some(0), true)),
        5 => Ok((1, Some(1), true)),
        6 => Ok((3, None, false)),
        7 => Ok((1, Some(0), true)),
        8 => Ok((1, None, false)),
        _ => Err(RuntimeError::new(
            "portable orientation",
            format!("invalid EXIF orientation {orientation}"),
        )),
    }
}

fn portrait_matte_dimensions(display_w: u32, display_h: u32) -> Result<(u32, u32)> {
    let half_w = (display_w / 2).max(2);
    let half_h = (display_h / 2).max(2);
    fit_even_dimensions(half_w, half_h, PORTRAIT_MATTE_MAX_SIZE)
}

fn fit_even_dimensions(width: u32, height: u32, max_side: u32) -> Result<(u32, u32)> {
    if width == 0 || height == 0 || max_side < 2 {
        return Err(RuntimeError::new(
            "portable geometry",
            "image dimensions must be positive",
        ));
    }
    let scale = (f64::from(max_side) / f64::from(width.max(height))).min(1.0);
    let out_w =
        ((f64::from(width) * scale / 2.0).round() * 2.0).clamp(2.0, f64::from(max_side)) as u32;
    let out_h =
        ((f64::from(height) * scale / 2.0).round() * 2.0).clamp(2.0, f64::from(max_side)) as u32;
    Ok((out_w, out_h))
}

fn extract_and_resize_mask(
    masks: &BTreeMap<String, AppleL8Mask>,
    role: &str,
    target_w: u32,
    target_h: u32,
) -> Result<AppleL8Mask> {
    let mask = masks.get(role).ok_or_else(|| {
        RuntimeError::new(
            "portable Portrait semantic matte",
            format!("xdremux-infer omitted required '{role}' mask"),
        )
    })?;
    resize_l8_bilinear(mask, target_w, target_h)
}

#[allow(clippy::too_many_arguments)]
fn orient_and_resize_l8(
    pixels: &[u8],
    width: u32,
    height: u32,
    turns: u8,
    mirror_axis: Option<u8>,
    mirror_first: bool,
    target_w: u32,
    target_h: u32,
) -> Result<AppleL8Mask> {
    let (ow, oh, oriented) =
        orient_heif_l8(pixels, width, height, turns, mirror_axis, mirror_first).map_err(
            |error| RuntimeError::external("portable Portrait prior orientation", error),
        )?;
    let mask = AppleL8Mask::new(ow, oh, oriented)
        .map_err(|error| RuntimeError::external("portable Portrait prior mask", error))?;
    resize_l8_bilinear(&mask, target_w, target_h)
}

pub(crate) fn resize_l8_bilinear(
    mask: &AppleL8Mask,
    target_w: u32,
    target_h: u32,
) -> Result<AppleL8Mask> {
    if target_w == 0 || target_h == 0 {
        return Err(RuntimeError::new(
            "portable L8 resize",
            "target dimensions must be non-zero",
        ));
    }
    if mask.width == target_w && mask.height == target_h {
        return Ok(mask.clone());
    }
    let sw = mask.width as usize;
    let sh = mask.height as usize;
    let dw = target_w as usize;
    let dh = target_h as usize;
    let mut out = vec![0_u8; dw * dh];
    for y in 0..dh {
        let fy = ((y as f64 + 0.5) * sh as f64 / dh as f64 - 0.5).clamp(0.0, (sh - 1) as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f64;
        for x in 0..dw {
            let fx = ((x as f64 + 0.5) * sw as f64 / dw as f64 - 0.5).clamp(0.0, (sw - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f64;
            let v00 = f64::from(mask.pixels[y0 * sw + x0]);
            let v10 = f64::from(mask.pixels[y0 * sw + x1]);
            let v01 = f64::from(mask.pixels[y1 * sw + x0]);
            let v11 = f64::from(mask.pixels[y1 * sw + x1]);
            let top = v00 + (v10 - v00) * tx;
            let bot = v01 + (v11 - v01) * tx;
            out[y * dw + x] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
        }
    }
    AppleL8Mask::new(target_w, target_h, out)
        .map_err(|error| RuntimeError::external("portable L8 resize", error))
}

fn resize_f32_bilinear(
    src: &[f32],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<f32>> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() != sw * sh {
        return Err(RuntimeError::new(
            "portable depth resize",
            "invalid depth plane dimensions",
        ));
    }
    if sw == dw && sh == dh {
        return Ok(src.to_vec());
    }
    let mut out = vec![0.0_f32; dw * dh];
    for y in 0..dh {
        let fy = ((y as f64 + 0.5) * sh as f64 / dh as f64 - 0.5).clamp(0.0, (sh - 1) as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f64;
        for x in 0..dw {
            let fx = ((x as f64 + 0.5) * sw as f64 / dw as f64 - 0.5).clamp(0.0, (sw - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f64;
            let v00 = f64::from(src[y0 * sw + x0]);
            let v10 = f64::from(src[y0 * sw + x1]);
            let v01 = f64::from(src[y1 * sw + x0]);
            let v11 = f64::from(src[y1 * sw + x1]);
            let top = v00 + (v10 - v00) * tx;
            let bot = v01 + (v11 - v01) * tx;
            out[y * dw + x] = (top + (bot - top) * ty) as f32;
        }
    }
    Ok(out)
}

fn tighten_rgb8_raster(raster: &Raster8) -> Result<Vec<u8>> {
    if raster.format != RasterPixelFormat::Rgb8 {
        return Err(RuntimeError::new(
            "portable Portrait decode",
            "expected RGB8 raster",
        ));
    }
    let row_bytes = raster.width as usize * 3;
    if raster.bytes_per_row == row_bytes {
        return Ok(raster.data.clone());
    }
    let mut tight = Vec::with_capacity(row_bytes * raster.height as usize);
    for row in raster
        .data
        .chunks_exact(raster.bytes_per_row)
        .take(raster.height as usize)
    {
        tight.extend_from_slice(&row[..row_bytes]);
    }
    Ok(tight)
}

fn undo_heif_f16(
    data: &[u8],
    display_width: u32,
    display_height: u32,
    quarter_turns_ccw: u8,
    mirror_axis: Option<u8>,
    mirror_before_rotation: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    let dw = display_width as usize;
    let dh = display_height as usize;
    if dw == 0 || dh == 0 || data.len() != dw * dh * 2 {
        return Err(RuntimeError::new(
            "portable disparity orientation",
            "invalid f16 disparity buffer size",
        ));
    }
    let (cw, ch) = if quarter_turns_ccw & 1 == 1 {
        (dh, dw)
    } else {
        (dw, dh)
    };
    let mirror = |x: usize, y: usize, w: usize, h: usize| match mirror_axis {
        Some(0) => (x, h - 1 - y),
        Some(1) => (w - 1 - x, y),
        _ => (x, y),
    };
    let mut coded = vec![0_u8; cw * ch * 2];
    for y in 0..ch {
        for x in 0..cw {
            let (px, py) = if mirror_before_rotation {
                mirror(x, y, cw, ch)
            } else {
                (x, y)
            };
            let (px, py) = match quarter_turns_ccw {
                0 => (px, py),
                1 => (py, cw - 1 - px),
                2 => (cw - 1 - px, ch - 1 - py),
                3 => (ch - 1 - py, px),
                _ => {
                    return Err(RuntimeError::new(
                        "portable disparity orientation",
                        "invalid HEIF quarter turns",
                    ))
                }
            };
            let (px, py) = if mirror_before_rotation {
                (px, py)
            } else {
                mirror(px, py, dw, dh)
            };
            let src = (py * dw + px) * 2;
            let dst = (y * cw + x) * 2;
            coded[dst..dst + 2].copy_from_slice(&data[src..src + 2]);
        }
    }
    Ok((cw as u32, ch as u32, coded))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use xdremux_engine::PortableModelProfile;

    fn write_stub_portrait_helper(dir: &Path) -> PathBuf {
        let path = dir.join("fake-xdremux-infer.py");
        let script = r#"#!/usr/bin/env python3
import hashlib, json, pathlib, struct, sys

for line in sys.stdin:
    req = json.loads(line)
    op = req.get("operation")
    if op == "capabilities":
        print(json.dumps({
            "schema_version": 1, "ok": True,
            "capabilities": {
                "profile": "standard", "manifest_sha256": "a" * 64,
                "execution_provider": "StubCPU", "onnxruntime_available": True,
                "available_roles": ["depth", "person", "skin", "hair", "teeth", "glasses"],
                "research_models_enabled": []
            }
        }), flush=True)
        continue
    if op == "infer-portrait":
        stage = pathlib.Path(req["staging_dir"])
        w = int(req["width"])
        h = int(req["height"])
        mw = max(16, (w // 4) & ~1)
        mh = max(16, (h // 4) & ~1)
        masks = {}
        for role, val in [("person", 220), ("skin", 180), ("hair", 140), ("teeth", 24), ("glasses", 12)]:
            raw = bytearray(mw * mh)
            x0, x1 = mw // 4, (3 * mw) // 4
            fill = bytes([val]) * (x1 - x0)
            for y in range(mh // 4, (3 * mh) // 4):
                row_start = y * mw + x0
                raw[row_start:row_start + (x1 - x0)] = fill
            p = stage / f"{role}.l8"
            p.write_bytes(raw)
            masks[role] = {
                "path": str(p), "width": mw, "height": mh,
                "sha256": hashlib.sha256(raw).hexdigest(), "byte_len": len(raw)
            }
        depth_desc = None
        if req.get("need_depth"):
            dw, dh = 64, 64
            vals = []
            for y in range(dh):
                for x in range(dw):
                    dist = ((x - dw / 2) ** 2 + (y - dh / 2) ** 2) ** 0.5 / (dw / 2)
                    vals.append(1.2 + 4.0 * min(dist, 1.0))
            raw = struct.pack(f"<{dw * dh}f", *vals)
            dp = stage / "depth.f32"
            dp.write_bytes(raw)
            depth_desc = {
                "path": str(dp), "width": dw, "height": dh,
                "sha256": hashlib.sha256(raw).hexdigest(), "byte_len": len(raw)
            }
        print(json.dumps({
            "schema_version": 1, "ok": True,
            "portrait": {
                "manifest_sha256": "b" * 64,
                "execution_provider": "StubCPU",
                "masks": masks,
                "metric_depth_f32": depth_desc,
                "faces": [{
                    "bbox_xywh": [0.35, 0.25, 0.30, 0.30],
                    "confidence": 0.99,
                    "pose_deg": [0.0, 0.0, 0.0],
                    "landmarks_76": [[0.5, 0.4]] * 76
                }]
            }
        }), flush=True)
"#;
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn portable_portrait_converts_committed_oppo_fixture_preserving_hdr_and_depth() {
        let dir = tempfile::tempdir().unwrap();
        let helper = write_stub_portrait_helper(dir.path());
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic");
        let source = fs::read(fixture).unwrap();
        let output = dir.path().join("oppo-portable-portrait.heic");

        let runtime = PortableRuntime::new();
        let receipt = runtime
            .convert_portable_portrait_file(
                &source,
                &output,
                &PortablePortraitOptions {
                    infer: PortableInferConfig {
                        executable: helper,
                        models_dir: dir.path().to_path_buf(),
                        profile: PortableModelProfile::Standard,
                        allow_research_models: false,
                        timeout: Duration::from_secs(30),
                    },
                    focus_point: None,
                    simulated_aperture: None,
                },
            )
            .expect("portable OPPO Portrait conversion must succeed");

        assert_eq!(receipt.depth_source, PortraitDepthSource::CapturedOppo);
        assert_eq!(receipt.focus_source, PortraitFocusSource::SourceSubjectArea);
        assert!(receipt.has_hdr_gain_map);
        assert_eq!(
            receipt.evidence_class,
            VerificationEvidenceClass::PortableStructural
        );
        let bytes = fs::read(&output).unwrap();
        let facts = validate_portable_portrait_heif(&bytes).unwrap();
        assert!(facts.has_hdr_gain_map);
        assert!(facts.has_focus_xmp);
        assert_eq!(facts.semantic_roles.len(), 5);

        #[cfg(target_os = "macos")]
        {
            let adapter = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.build/debug/xdremux-apple-adapter");
            if adapter.is_file() {
                let native = runtime
                    .apple_image_auxiliary_facts(&adapter, &output)
                    .expect("macOS ImageIO must read portable OPPO Portrait HEIC");
                assert!(
                    native.satisfies_portrait_editing_with_gain_map(true),
                    "macOS ImageIO portrait oracle mismatch: {native:?}"
                );
            }
        }
    }

    #[test]
    fn portable_portrait_converts_pure_sdr_jpeg_without_fabricating_hdr_and_honors_focus_point() {
        let dir = tempfile::tempdir().unwrap();
        let helper = write_stub_portrait_helper(dir.path());

        // Create a synthetic 128x96 pure SDR JPEG (zero gain map).
        let mut sdr_rgb = Vec::with_capacity(128 * 96 * 3);
        for y in 0..96_u8 {
            for x in 0..128_u8 {
                sdr_rgb.extend_from_slice(&[x.wrapping_mul(2), y.wrapping_mul(2), 120]);
            }
        }
        let mut sdr_jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut sdr_jpeg, 90)
            .encode(&sdr_rgb, 128, 96, jpeg_encoder::ColorType::Rgb)
            .unwrap();

        let runtime = PortableRuntime::new();
        // Auto-focus (selects primary detected face)
        let out_face = dir.path().join("sdr-face-portrait.heic");
        let r_face = runtime
            .convert_portable_portrait_file(
                &sdr_jpeg,
                &out_face,
                &PortablePortraitOptions {
                    infer: PortableInferConfig {
                        executable: helper.clone(),
                        models_dir: dir.path().to_path_buf(),
                        profile: PortableModelProfile::Standard,
                        allow_research_models: false,
                        timeout: Duration::from_secs(30),
                    },
                    focus_point: None,
                    simulated_aperture: Some(2.8),
                },
            )
            .expect("pure SDR JPEG portrait must succeed");
        assert_eq!(
            r_face.depth_source,
            PortraitDepthSource::InferredMetricDepth
        );
        assert_eq!(r_face.focus_source, PortraitFocusSource::PrimaryFace);
        assert!(
            !r_face.has_hdr_gain_map,
            "pure SDR must never fabricate HDR"
        );
        let facts_face = validate_portable_portrait_heif(&fs::read(&out_face).unwrap()).unwrap();
        assert!(!facts_face.has_hdr_gain_map);

        #[cfg(target_os = "macos")]
        {
            let adapter = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../.build/debug/xdremux-apple-adapter");
            if adapter.is_file() {
                let native = runtime
                    .apple_image_auxiliary_facts(&adapter, &out_face)
                    .expect("macOS ImageIO must read pure SDR portable Portrait HEIC");
                assert!(
                    native.satisfies_portrait_editing_with_gain_map(false),
                    "macOS ImageIO pure SDR portrait oracle mismatch: {native:?}"
                );
            }
        }

        // Explicit --focus-point override
        let out_explicit = dir.path().join("sdr-explicit-portrait.heic");
        let r_explicit = runtime
            .convert_portable_portrait_file(
                &sdr_jpeg,
                &out_explicit,
                &PortablePortraitOptions {
                    infer: PortableInferConfig {
                        executable: helper,
                        models_dir: dir.path().to_path_buf(),
                        profile: PortableModelProfile::Standard,
                        allow_research_models: false,
                        timeout: Duration::from_secs(30),
                    },
                    focus_point: Some((0.25, 0.75)),
                    simulated_aperture: Some(1.8),
                },
            )
            .expect("explicit focus-point portrait must succeed");
        assert_eq!(r_explicit.focus_source, PortraitFocusSource::ExplicitPoint);
        assert!(!r_explicit.has_hdr_gain_map);
    }
}
