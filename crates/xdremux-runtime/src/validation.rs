use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use xdremux_codec::{JpegRasterDecodeRequest, RasterPixelFormat, ZuneJpegProvider};
use xdremux_engine::RasterDecoder;
use xdremux_format::dual_jpeg::{index_dual_layer_jpeg, DualLayerJpegIndex};
use xdremux_format::jpeg::JpegImage;
use xdremux_format::ChromaSampling;
use xdremux_heif::{validate_gain_map_semantics, validate_gain_map_structure, HdrOutputColor};
use xdremux_motion_photo::{apple, companion_video_path, Input, MotionPhoto, ParseOptions};

use crate::{Result, RuntimeError};

/// Check actual registered APP8 bytes against the indexed image boundaries.
/// Other APP8 namespaces are not registered metadata and are left alone.
pub(crate) fn read_registered_jpeg_carriers(
    bytes: &[u8],
    index: &DualLayerJpegIndex,
) -> Result<(bool, Option<xdremux_metadata::RegisteredHdrMetadata>)> {
    fn carriers<'a>(image: &JpegImage, bytes: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        image
            .segments
            .iter()
            .filter(|segment| segment.marker == 0xe8)
            .map(|segment| {
                bytes.get(segment.payload.clone()).ok_or_else(|| {
                    RuntimeError::new(
                        "registered JPEG metadata",
                        "APP8 payload is outside the image",
                    )
                })
            })
            .collect::<Result<Vec<_>>>()
            .map(|segments| {
                segments
                    .into_iter()
                    .filter(|payload| payload.starts_with(b"ITUT35"))
                    .collect()
            })
    }

    let base = carriers(&index.base, bytes)?;
    let gain = carriers(&index.gain_map, bytes)?;
    if base.len() > 1 || gain.len() > 1 {
        return Err(RuntimeError::new(
            "registered JPEG metadata",
            "duplicate registered APP8 declarations",
        ));
    }
    let base_present = if let Some(payload) = base.first() {
        let declared = xdremux_metadata::RegisteredJpegBaseDeclaration::parse_app8_payload(payload)
            .map_err(|error| RuntimeError::external("registered JPEG base declaration", error))?;
        let offsets = index.registered_offsets.ok_or_else(|| {
            RuntimeError::new(
                "registered JPEG metadata",
                "registered APP8 offset is unavailable",
            )
        })?;
        if declared.image_count != 2 || declared.offsets != vec![(offsets.raw, offsets.reduced)] {
            return Err(RuntimeError::new(
                "registered JPEG metadata",
                "registered APP8 offsets do not match the published image boundaries",
            ));
        }
        true
    } else {
        false
    };
    if !base_present && !gain.is_empty() {
        return Err(RuntimeError::new(
            "registered JPEG metadata",
            "enhanced registered metadata has no base declaration",
        ));
    }
    if base_present && gain.is_empty() {
        return Err(RuntimeError::new(
            "registered JPEG metadata",
            "registered base declaration has no enhanced APP8 payload",
        ));
    }
    let enhanced = gain
        .first()
        .map(|payload| {
            xdremux_metadata::RegisteredHdrMetadata::parse_app8_payload(payload)
                .map_err(|error| RuntimeError::external("registered JPEG enhanced metadata", error))
        })
        .transpose()?;
    Ok((base_present, enhanced))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IsoHdrValidationReport {
    pub input: PathBuf,
    pub primary_item_id: u32,
    pub tmap_item_id: u32,
    pub gain_map_item_id: u32,
    pub tile_item_ids: Vec<u32>,
    pub width: u32,
    pub height: u32,
    pub rows: u32,
    pub columns: u32,
    pub channel_count: u8,
    pub chroma_format_idc: u8,
    pub chroma_sampling: &'static str,
    pub luma_bit_depth: u8,
    pub chroma_bit_depth: u8,
    pub general_profile_idc: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantics: Option<IsoHdrSemanticsReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainMapValidationProfile {
    Structure,
    Semantics,
    Bt2020 {
        transfer: xdremux_metadata::HdrTransfer,
        decode_pixels: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IsoHdrSemanticsReport {
    pub metadata_channel_count: u8,
    pub use_base_color_space: bool,
    pub base_headroom_stops: f64,
    pub alternate_headroom_stops: f64,
    pub output_color: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_nclx: Option<[u16; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hdr_profile: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_color_space: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub static_metadata: Option<HdrStaticMetadataReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered_metadata: Option<RegisteredHdrProcessingReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded_hdr: Option<DecodedHdrReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HdrStaticMetadataReport {
    pub mastering_display_present: bool,
    pub content_light_level_present: bool,
    pub dynamic_metadata: &'static str,
}

/// Parsing is reported separately from pixel reconstruction and display adaptation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredHdrProcessingReport {
    pub static_metadata_present: bool,
    pub dynamic_metadata: &'static str,
    pub base_mapping: &'static str,
    pub combined_mapping: &'static str,
    pub display_adaptation: &'static str,
}

fn registered_report(
    metadata: &xdremux_metadata::RegisteredHdrMetadata,
) -> RegisteredHdrProcessingReport {
    let mapping_state = |mapping: Option<&xdremux_metadata::RegisteredMapping>| match mapping {
        None => "not-present",
        Some(xdremux_metadata::RegisteredMapping::Disabled) => "disabled",
        Some(xdremux_metadata::RegisteredMapping::Lut(_)) => "parsed-not-applied",
    };
    RegisteredHdrProcessingReport {
        static_metadata_present: metadata.static_metadata.is_some(),
        dynamic_metadata: if metadata.dynamic_metadata.is_some() {
            "syntax-checked"
        } else {
            "not-present"
        },
        base_mapping: mapping_state(
            metadata
                .mapping_extension
                .as_ref()
                .and_then(|m| m.base.as_ref()),
        ),
        combined_mapping: mapping_state(
            metadata
                .mapping_extension
                .as_ref()
                .and_then(|m| m.combined.as_ref()),
        ),
        display_adaptation: "not-applied",
    }
}

pub(crate) fn require_supported_mapping(
    metadata: Option<&xdremux_metadata::RegisteredHdrMetadata>,
) -> Result<()> {
    if let Some(extension) = metadata.and_then(|m| m.mapping_extension.as_ref()) {
        for (role, mapping) in [("base", &extension.base), ("combined", &extension.combined)] {
            if matches!(mapping, Some(xdremux_metadata::RegisteredMapping::Lut(_))) {
                return Err(RuntimeError::new("registered mapping", format!("the enabled {role} mapping has no verified LUT domain and channel semantics; pixel reconstruction cannot ignore it")));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DecodedHdrReport {
    pub width: usize,
    pub height: usize,
    pub base_decode_bit_depth: u8,
    pub gain_map_decode_bit_depth: u8,
    pub color_space: &'static str,
    pub sample_units: &'static str,
    pub minimum_rgb: [f32; 3],
    pub maximum_rgb: [f32; 3],
}

fn decode_hdr(
    source: &[u8],
    profile: &xdremux_heif::HdrProfileSemantics,
) -> Result<DecodedHdrReport> {
    let (image, base_bits, gain_bits) = reconstruct_hdr_pixels(source, profile)?;
    let mut minimum_rgb = [f32::INFINITY; 3];
    let mut maximum_rgb = [f32::NEG_INFINITY; 3];
    for pixel in image.samples.as_chunks::<3>().0 {
        for c in 0..3 {
            minimum_rgb[c] = minimum_rgb[c].min(pixel[c]);
            maximum_rgb[c] = maximum_rgb[c].max(pixel[c]);
        }
    }
    Ok(DecodedHdrReport {
        width: image.width,
        height: image.height,
        base_decode_bit_depth: base_bits,
        gain_map_decode_bit_depth: gain_bits,
        color_space: "linear-bt2020",
        sample_units: "relative-to-sdr-white",
        minimum_rgb,
        maximum_rgb,
    })
}

fn reconstruct_hdr_pixels(
    source: &[u8],
    profile: &xdremux_heif::HdrProfileSemantics,
) -> Result<(xdremux_hdr::SceneLinearRgb, u8, u8)> {
    require_supported_mapping(profile.registered_metadata.as_ref())?;
    let decoder = xdremux_codec::LibHeifProvider::new();
    let structure = &profile.semantics.structure;
    let mut base = decoder
        .decode_coded_item_normalized(source, structure.primary_item_id, 3)
        .map_err(|e| RuntimeError::external("HDR base decode", e))?;
    let gain = decoder
        .decode_coded_item_normalized(source, structure.gain_map_item_id, structure.channel_count)
        .map_err(|e| RuntimeError::external("HDR Gain Map decode", e))?;
    for value in &mut base.samples {
        *value = xdremux_hdr::decode_srgb(f64::from(*value)) as f32;
    }
    let image = xdremux_hdr::reconstruct_bt2020_hdr(
        &xdremux_hdr::SceneLinearRgb {
            width: base.width as usize,
            height: base.height as usize,
            samples: base.samples,
        },
        xdremux_hdr::GainMapSamples {
            width: gain.width as usize,
            height: gain.height as usize,
            channels: usize::from(gain.channels),
            data: &gain.samples,
        },
        &profile.semantics.metadata,
        profile.base_color_space,
    )
    .map_err(|e| RuntimeError::external("HDR pixel reconstruction", e))?;
    Ok((image, base.bit_depth, gain.bit_depth))
}

/// Decode both images of a two-image JPEG and reconstruct relative linear
/// BT.2020 RGB with the declared Gain Map operation.
///
/// The base is interpreted with the JPEG ICC profile, or sRGB when the file has
/// none. No display transform is applied.
pub fn reconstruct_dual_layer_jpeg_hdr(bytes: &[u8]) -> Result<xdremux_hdr::SceneLinearRgb> {
    let index = index_dual_layer_jpeg(bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG structure", error))?;
    let (_, registered) = read_registered_jpeg_carriers(bytes, &index)?;
    require_supported_mapping(registered.as_ref())?;
    let decoder = ZuneJpegProvider::new();
    let base = decoder
        .decode_raster(&JpegRasterDecodeRequest {
            data: jpeg_range(bytes, &index.base.range, "primary image")?,
            format: RasterPixelFormat::Rgb8,
        })
        .map_err(|error| RuntimeError::external("dual-layer JPEG base decode", error))?;
    let gain_bytes = jpeg_range(bytes, &index.gain_map.range, "gain-map image")?;
    let gain_format = match index.gain_map.frame.component_count() {
        1 => RasterPixelFormat::Mono8,
        3 => RasterPixelFormat::Rgb8,
        count => {
            return Err(RuntimeError::new(
                "dual-layer JPEG structure",
                format!("the gain-map image has {count} components"),
            ))
        }
    };
    let gain = decoder
        .decode_raster(&JpegRasterDecodeRequest {
            data: gain_bytes.clone(),
            format: gain_format,
        })
        .map_err(|error| RuntimeError::external("dual-layer JPEG gain-map decode", error))?;
    let metadata = xdremux_metadata::parse_ultrahdr_gain_map_metadata(&gain_bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG metadata", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "dual-layer JPEG metadata",
                "the gain-map image declares no metadata",
            )
        })?;
    let icc = index
        .base
        .icc_profile(bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG ICC", error))?;
    let base_space = match icc.as_deref() {
        Some(profile) => xdremux_metadata::identify_sdr_color_space(Some(profile), None)
            .map_err(|error| RuntimeError::external("dual-layer JPEG ICC", error))?,
        None => xdremux_metadata::SdrColorSpace::Srgb,
    };
    let alternate_icc = index
        .gain_map
        .icc_profile(bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG alternate ICC", error))?;
    let alternate_primaries = match alternate_icc.as_deref() {
        Some(profile) if metadata.use_base_color_space => {
            xdremux_metadata::validate_iso_alternate_icc(profile, metadata.hdr_capacity_max > 0.0)
                .map_err(|error| RuntimeError::external("dual-layer JPEG alternate ICC", error))?;
            None
        }
        Some(profile) => Some(
            xdremux_metadata::iso_alternate_colour_primaries(
                profile,
                metadata.hdr_capacity_max > 0.0,
            )
            .map_err(|error| RuntimeError::external("dual-layer JPEG alternate ICC", error))?,
        ),
        None => None,
    };
    // Without an alternate ICC the application space is the base space,
    // including a zero use_base_colour_space flag.
    let application_primaries = match alternate_primaries {
        None => base_space.into(),
        Some(1) => xdremux_hdr::LinearRgbPrimaries::Bt709,
        Some(9) => xdremux_hdr::LinearRgbPrimaries::Bt2020,
        Some(12) => xdremux_hdr::LinearRgbPrimaries::DisplayP3,
        Some(_) => {
            return Err(RuntimeError::new(
                "dual-layer JPEG alternate ICC",
                "unsupported application primaries",
            ))
        }
    };

    let width = usize::try_from(base.width)
        .map_err(|_| RuntimeError::new("dual-layer JPEG base decode", "width exceeds usize"))?;
    let height = usize::try_from(base.height)
        .map_err(|_| RuntimeError::new("dual-layer JPEG base decode", "height exceeds usize"))?;
    let mut samples = Vec::with_capacity(width * height * 3);
    for row in 0..height {
        let start = row
            .checked_mul(base.bytes_per_row)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG base decode", "row offset"))?;
        let end = start
            .checked_add(width * 3)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG base decode", "row end"))?;
        let slice = base
            .data
            .get(start..end)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG base decode", "row samples"))?;
        for value in slice {
            samples.push(xdremux_hdr::decode_srgb(f64::from(*value) / 255.0) as f32);
        }
    }
    let gain_channels = match gain.format {
        RasterPixelFormat::Mono8 => 1usize,
        RasterPixelFormat::Rgb8 => 3usize,
    };
    let gain_width = usize::try_from(gain.width)
        .map_err(|_| RuntimeError::new("dual-layer JPEG gain-map decode", "width exceeds usize"))?;
    let gain_height = usize::try_from(gain.height).map_err(|_| {
        RuntimeError::new("dual-layer JPEG gain-map decode", "height exceeds usize")
    })?;
    let mut gain_samples = Vec::with_capacity(gain_width * gain_height * gain_channels);
    for row in 0..gain_height {
        let start = row
            .checked_mul(gain.bytes_per_row)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG gain-map decode", "row offset"))?;
        let end = start
            .checked_add(gain_width * gain_channels)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG gain-map decode", "row end"))?;
        let slice = gain
            .data
            .get(start..end)
            .ok_or_else(|| RuntimeError::new("dual-layer JPEG gain-map decode", "row samples"))?;
        for value in slice {
            gain_samples.push(f32::from(*value) / 255.0);
        }
    }

    xdremux_hdr::reconstruct_bt2020_hdr_in_space(
        &xdremux_hdr::SceneLinearRgb {
            width,
            height,
            samples,
        },
        xdremux_hdr::GainMapSamples {
            width: gain_width,
            height: gain_height,
            channels: gain_channels,
            data: &gain_samples,
        },
        &metadata,
        base_space,
        application_primaries,
    )
    .map_err(|error| RuntimeError::external("dual-layer JPEG reconstruction", error))
}

fn jpeg_range(
    bytes: &[u8],
    range: &std::ops::Range<usize>,
    context: &'static str,
) -> Result<Vec<u8>> {
    bytes
        .get(range.clone())
        .map(|slice| slice.to_vec())
        .ok_or_else(|| {
            RuntimeError::new(
                "dual-layer JPEG structure",
                format!("{context} is outside the file"),
            )
        })
}

fn decoded_hdr_report(image: &xdremux_hdr::SceneLinearRgb) -> DecodedHdrReport {
    let mut minimum_rgb = [f32::INFINITY; 3];
    let mut maximum_rgb = [f32::NEG_INFINITY; 3];
    for pixel in image.samples.as_chunks::<3>().0 {
        for channel in 0..3 {
            minimum_rgb[channel] = minimum_rgb[channel].min(pixel[channel]);
            maximum_rgb[channel] = maximum_rgb[channel].max(pixel[channel]);
        }
    }
    DecodedHdrReport {
        width: image.width,
        height: image.height,
        base_decode_bit_depth: 8,
        gain_map_decode_bit_depth: 8,
        color_space: "linear-bt2020",
        sample_units: "relative-to-sdr-white",
        minimum_rgb,
        maximum_rgb,
    }
}

/// Validate a two-image JPEG and optionally decode its reconstructed pixels.
pub fn validate_dual_layer_jpeg(
    input: &Path,
    bytes: &[u8],
    decode_pixels: bool,
) -> Result<DualLayerJpegValidationReport> {
    let index: DualLayerJpegIndex = index_dual_layer_jpeg(bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG structure", error))?;
    let (_, registered) = read_registered_jpeg_carriers(bytes, &index)?;
    if !index.base_has_iso_declaration {
        return Err(RuntimeError::new(
            "dual-layer JPEG structure",
            "the primary image does not declare ISO 21496-1 metadata",
        ));
    }
    if !index.gain_map_has_iso_parameters {
        return Err(RuntimeError::new(
            "dual-layer JPEG structure",
            "the gain-map image does not carry ISO 21496-1 parameters",
        ));
    }
    let gain_bytes = jpeg_range(bytes, &index.gain_map.range, "gain-map image")?;
    let metadata = xdremux_metadata::parse_ultrahdr_gain_map_metadata(&gain_bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG metadata", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "dual-layer JPEG metadata",
                "the gain-map image declares no metadata",
            )
        })?;
    let decoded_hdr = if decode_pixels {
        Some(decoded_hdr_report(&reconstruct_dual_layer_jpeg_hdr(bytes)?))
    } else {
        None
    };
    Ok(DualLayerJpegValidationReport {
        input: input.to_path_buf(),
        base_width: index.base.frame.width,
        base_height: index.base.frame.height,
        base_components: index.base.frame.component_count(),
        gain_map_width: index.gain_map.frame.width,
        gain_map_height: index.gain_map.frame.height,
        gain_map_components: index.gain_map.frame.component_count(),
        mp_image_count: index.mp.image_count,
        base_iso_declaration: index.base_has_iso_declaration,
        gain_map_iso_parameters: index.gain_map_has_iso_parameters,
        base_icc_present: index.base_has_icc,
        parameter_sets: metadata.channel_count,
        use_base_color_space: metadata.use_base_color_space,
        base_headroom_stops: metadata.hdr_capacity_min,
        alternate_headroom_stops: metadata.hdr_capacity_max,
        registered_metadata: registered.as_ref().map(registered_report),
        decoded_hdr,
    })
}

/// Decode the final container and reconstruct its alternate as relative linear
/// BT.2020 RGB. This does not apply a display OOTF or dynamic tone mapping.
pub fn reconstruct_hdr_gain_map(
    source: &[u8],
    transfer: xdremux_metadata::HdrTransfer,
) -> Result<xdremux_hdr::SceneLinearRgb> {
    let profile = xdremux_heif::validate_hdr_gain_map_profile(source, transfer)
        .map_err(|e| RuntimeError::external("HDR profile validation", e))?;
    reconstruct_hdr_pixels(source, &profile).map(|(image, _, _)| image)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LivePhotoValidationReport {
    pub input: PathBuf,
    pub image: PathBuf,
    pub video: PathBuf,
    pub content_identifier: String,
    pub still_time_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum ValidationReport {
    IsoHdrHeif(IsoHdrValidationReport),
    DualLayerJpeg(DualLayerJpegValidationReport),
    LivePhoto(LivePhotoValidationReport),
}

impl ValidationReport {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::IsoHdrHeif(_) => "iso-hdr-heif",
            Self::DualLayerJpeg(_) => "dual-layer-jpeg",
            Self::LivePhoto(_) => "live-photo",
        }
    }
}

/// Structure, carriers and optional reconstructed pixels of a two-image JPEG.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DualLayerJpegValidationReport {
    pub input: PathBuf,
    pub base_width: u16,
    pub base_height: u16,
    pub base_components: u8,
    pub gain_map_width: u16,
    pub gain_map_height: u16,
    pub gain_map_components: u8,
    pub mp_image_count: u32,
    pub base_iso_declaration: bool,
    pub gain_map_iso_parameters: bool,
    pub base_icc_present: bool,
    pub parameter_sets: u8,
    pub use_base_color_space: bool,
    pub base_headroom_stops: f64,
    pub alternate_headroom_stops: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered_metadata: Option<RegisteredHdrProcessingReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoded_hdr: Option<DecodedHdrReport>,
}

fn chroma_sampling_name(value: ChromaSampling) -> &'static str {
    match value {
        ChromaSampling::Mono400 => "4:0:0",
        ChromaSampling::Yuv420 => "4:2:0",
        ChromaSampling::Yuv422 => "4:2:2",
        ChromaSampling::Yuv444 => "4:4:4",
    }
}

fn read_file(path: &Path, context: &'static str) -> Result<Vec<u8>> {
    fs::read(path).map_err(|error| RuntimeError::external(context, error))
}

fn validate_iso_hdr(
    input: &Path,
    bytes: &[u8],
    profile: GainMapValidationProfile,
) -> Result<ValidationReport> {
    let structure = validate_gain_map_structure(bytes)
        .map_err(|error| RuntimeError::external("ISO HDR HEIF validation", error))?;
    let semantics = if profile != GainMapValidationProfile::Structure {
        let observed = validate_gain_map_semantics(bytes)
            .map_err(|error| RuntimeError::external("ISO HDR HEIF semantics", error))?;
        let hdr_metadata = xdremux_heif::extract_hdr_metadata(bytes)
            .map_err(|error| RuntimeError::external("ISO HDR HEIF metadata", error))?;
        let (output_color, output_nclx) = match observed.output_color {
            HdrOutputColor::Nclx {
                primaries,
                transfer,
                matrix,
                ..
            } => ("nclx", Some([primaries, transfer, matrix])),
            HdrOutputColor::Icc => ("icc", None),
        };
        let strict = if let GainMapValidationProfile::Bt2020 { transfer, .. } = profile {
            Some(
                xdremux_heif::validate_hdr_gain_map_profile(bytes, transfer)
                    .map_err(|e| RuntimeError::external("HDR profile validation", e))?,
            )
        } else {
            None
        };
        let decoded_hdr = if matches!(
            profile,
            GainMapValidationProfile::Bt2020 {
                decode_pixels: true,
                ..
            }
        ) {
            Some(decode_hdr(bytes, strict.as_ref().unwrap())?)
        } else {
            None
        };
        Some(IsoHdrSemanticsReport {
            metadata_channel_count: observed.metadata.channel_count,
            use_base_color_space: observed.metadata.use_base_color_space,
            base_headroom_stops: observed.metadata.hdr_capacity_min,
            alternate_headroom_stops: observed.metadata.hdr_capacity_max,
            output_color,
            output_nclx,
            hdr_profile: match profile {
                GainMapValidationProfile::Bt2020 {
                    transfer: xdremux_metadata::HdrTransfer::Pq,
                    ..
                } => Some("bt2020-pq"),
                GainMapValidationProfile::Bt2020 {
                    transfer: xdremux_metadata::HdrTransfer::Hlg,
                    ..
                } => Some("bt2020-hlg"),
                _ => None,
            },
            base_color_space: strict.as_ref().map(|p| match p.base_color_space {
                xdremux_metadata::SdrColorSpace::Srgb => "srgb",
                xdremux_metadata::SdrColorSpace::DisplayP3 => "display-p3",
            }),
            static_metadata: strict.as_ref().map(|p| HdrStaticMetadataReport {
                mastering_display_present: p.static_metadata.mastering_display.is_some(),
                content_light_level_present: p.static_metadata.content_light_level.is_some(),
                dynamic_metadata: if p
                    .registered_metadata
                    .as_ref()
                    .is_some_and(|m| m.dynamic_metadata.is_some())
                {
                    "syntax-checked"
                } else {
                    "not-present"
                },
            }),
            registered_metadata: hdr_metadata
                .registered_metadata
                .as_ref()
                .map(registered_report),
            decoded_hdr,
        })
    } else {
        None
    };
    Ok(ValidationReport::IsoHdrHeif(IsoHdrValidationReport {
        input: input.to_path_buf(),
        primary_item_id: structure.primary_item_id,
        tmap_item_id: structure.tmap_item_id,
        gain_map_item_id: structure.gain_map_item_id,
        tile_item_ids: structure.tile_item_ids,
        width: structure.width,
        height: structure.height,
        rows: structure.rows,
        columns: structure.columns,
        channel_count: structure.channel_count,
        chroma_format_idc: structure.chroma_format_idc,
        chroma_sampling: chroma_sampling_name(structure.chroma_sampling),
        luma_bit_depth: structure.luma_bit_depth,
        chroma_bit_depth: structure.chroma_bit_depth,
        general_profile_idc: structure.general_profile_idc,
        semantics,
    }))
}

fn validate_live_photo_pair(
    input: &Path,
    image: &Path,
    video: &Path,
    image_bytes: Option<Vec<u8>>,
) -> Result<ValidationReport> {
    let image_bytes = match image_bytes {
        Some(bytes) => bytes,
        None => read_file(image, "Live Photo still read")?,
    };
    let video_bytes = read_file(video, "Live Photo movie read")?;

    let (image_identifier, presentation) = validate_apple_pair_bytes(&image_bytes, &video_bytes)?;
    let still_time_seconds = presentation.seconds();

    Ok(ValidationReport::LivePhoto(LivePhotoValidationReport {
        input: input.to_path_buf(),
        image: image.to_path_buf(),
        video: video.to_path_buf(),
        content_identifier: image_identifier,
        still_time_seconds,
    }))
}

pub(crate) fn validate_apple_pair_bytes(
    image_bytes: &[u8],
    video_bytes: &[u8],
) -> Result<(String, xdremux_motion_photo::MediaTime)> {
    let image_identifier = apple::read_still_identifier(image_bytes)
        .map_err(|error| RuntimeError::external("Live Photo still validation", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "Live Photo still validation",
                "HEIC/HEIF is missing the Apple ContentIdentifier MakerNote",
            )
        })?;
    let video_identifier = apple::read_movie_identifier(video_bytes)
        .map_err(|error| RuntimeError::external("Live Photo movie validation", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "Live Photo movie validation",
                "MOV is missing the QuickTime ContentIdentifier metadata",
            )
        })?;
    if image_identifier != video_identifier {
        return Err(RuntimeError::new(
            "Live Photo pair validation",
            format!(
                "ContentIdentifier mismatch: still {image_identifier}, movie {video_identifier}"
            ),
        ));
    }

    let presentation = apple::read_presentation(video_bytes)
        .map_err(|error| RuntimeError::external("Live Photo still-time validation", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "Live Photo still-time validation",
                "MOV is missing the still-image-time metadata sample",
            )
        })?;
    match MotionPhoto::parse(
        Input::ApplePair {
            still: image_bytes,
            movie: video_bytes,
        },
        ParseOptions::strict(),
    ) {
        Ok(_) => {}
        Err(xdremux_motion_photo::MotionPhotoReadError::InvalidStill)
            if !image_bytes.starts_with(&[0xff, 0xd8]) =>
        {
            // Camera HEICs can carry many XMP items associated only with
            // auxiliary images. Pairing needs the coded primary, Apple
            // identifier and tracked presentation, independent of XMP export.
            xdremux_heif::primary_coded_geometry(image_bytes)
                .map_err(|e| RuntimeError::external("Live Photo HEIF primary validation", e))?;
            xdremux_motion_photo::remux::track_summary(video_bytes)
                .map_err(|e| RuntimeError::external("Live Photo MOV track validation", e))?;
        }
        Err(e) => return Err(RuntimeError::external("Live Photo pair validation", e)),
    }
    Ok((image_identifier, presentation))
}

fn companion_still_path(video: &Path) -> Result<PathBuf> {
    let heic = video.with_extension("heic");
    if heic.is_file() {
        return Ok(heic);
    }
    let heif = video.with_extension("heif");
    if heif.is_file() {
        return Ok(heif);
    }
    Err(RuntimeError::new(
        "Live Photo pair validation",
        format!("no sibling HEIC/HEIF still exists for {}", video.display()),
    ))
}

pub fn validate_media_file(input: &Path) -> Result<ValidationReport> {
    validate_media_file_with_profile(input, GainMapValidationProfile::Structure)
}

pub fn validate_media_file_with_profile(
    input: &Path,
    profile: GainMapValidationProfile,
) -> Result<ValidationReport> {
    if profile != GainMapValidationProfile::Structure
        && !input.extension().is_some_and(|value| {
            value.eq_ignore_ascii_case("heic")
                || value.eq_ignore_ascii_case("heif")
                || value.eq_ignore_ascii_case("jpg")
                || value.eq_ignore_ascii_case("jpeg")
        })
    {
        return Err(RuntimeError::new(
            "ISO HDR HEIF semantics",
            "semantic validation requires a standalone HEIC/HEIF or two-image JPEG input",
        ));
    }
    if input
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pvt"))
    {
        let members = crate::live_photo_package::read_members(input)?;
        return validate_live_photo_pair(input, &members.image, &members.video, None);
    }
    if !input.is_file() {
        return Err(RuntimeError::new(
            "media validation",
            format!("input file does not exist: {}", input.display()),
        ));
    }
    let extension = input
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();

    if extension.eq_ignore_ascii_case("mov") {
        let image = companion_still_path(input)?;
        return validate_live_photo_pair(input, &image, input, None);
    }
    if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        if matches!(profile, GainMapValidationProfile::Bt2020 { .. }) {
            return Err(RuntimeError::new(
                "dual-layer JPEG validation",
                "an explicit BT.2020 profile describes HEIF output, not a two-image JPEG",
            ));
        }
        let bytes = read_file(input, "dual-layer JPEG read")?;
        let decode_pixels = profile == GainMapValidationProfile::Semantics;
        return Ok(ValidationReport::DualLayerJpeg(validate_dual_layer_jpeg(
            input,
            &bytes,
            decode_pixels,
        )?));
    }
    if !extension.eq_ignore_ascii_case("heic") && !extension.eq_ignore_ascii_case("heif") {
        return Err(RuntimeError::new(
            "media validation",
            "validate currently accepts ISO HDR HEIC/HEIF, a two-image JPEG, or a Live Photo HEIC/HEIF/MOV pair",
        ));
    }

    let bytes = read_file(input, "media validation read")?;
    let apple_identifier = apple::read_still_identifier(&bytes)
        .map_err(|error| RuntimeError::external("Live Photo still probe", error))?;
    if apple_identifier.is_some() {
        if profile != GainMapValidationProfile::Structure {
            return Err(RuntimeError::new(
                "ISO HDR HEIF semantics",
                "semantic validation expects a standalone HDR image, not a Live Photo pair",
            ));
        }
        let video = companion_video_path(input);
        if !video.is_file() {
            return Err(RuntimeError::new(
                "Live Photo pair validation",
                format!(
                    "still declares an Apple ContentIdentifier but sibling movie is missing: {}",
                    video.display()
                ),
            ));
        }
        return validate_live_photo_pair(input, input, &video, Some(bytes));
    }

    validate_iso_hdr(input, &bytes, profile)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortablePortraitValidationReport {
    pub input: PathBuf,
    pub evidence_class: &'static str,
    pub has_hdr_gain_map: bool,
    pub disparity_item_id: u32,
    pub disparity_subtype_len: usize,
    pub has_focus_xmp: bool,
    pub semantic_roles: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortableStylesValidationReport {
    pub input: PathBuf,
    pub evidence_class: &'static str,
    pub has_styles_metadata: bool,
    pub has_texture_metadata: bool,
    pub linear_thumbnail_width: u32,
    pub linear_thumbnail_height: u32,
    pub styles_semantic_roles: Vec<&'static str>,
    pub texture_aux_count: usize,
    pub maker_apple_tag25_flags: Option<u32>,
}

/// Structurally validate an Apple Portrait HEIC (HDR or pure SDR) purely in
/// Rust on any OS. Reports `evidence_class = "portable-structural"`.
pub fn validate_portable_portrait_file(
    input: impl AsRef<Path>,
) -> Result<PortablePortraitValidationReport> {
    let input = input.as_ref();
    let bytes = read_file(input, "portable Portrait validation read")?;
    let facts = xdremux_heif::validate_portable_portrait_heif(&bytes)
        .map_err(|error| RuntimeError::external("portable Portrait validation", error))?;
    Ok(PortablePortraitValidationReport {
        input: input.to_path_buf(),
        evidence_class: xdremux_engine::VerificationEvidenceClass::PortableStructural.as_str(),
        has_hdr_gain_map: facts.has_hdr_gain_map,
        disparity_item_id: facts.disparity_item_id,
        disparity_subtype_len: facts.disparity_subtype_len,
        has_focus_xmp: facts.has_focus_xmp,
        semantic_roles: facts
            .semantic_roles
            .into_iter()
            .map(xdremux_heif::AppleSemanticMatteRole::auxiliary_type)
            .collect(),
    })
}

/// Structurally validate a combined Photographic Styles + Texture Styles HDR
/// HEIC purely in Rust on any OS. Reports `evidence_class = "portable-structural"`.
pub fn validate_portable_styles_file(
    input: impl AsRef<Path>,
) -> Result<PortableStylesValidationReport> {
    let input = input.as_ref();
    let bytes = read_file(input, "portable Styles validation read")?;
    let expected_dict = xdremux_engine::apple_style_maker_apple_dictionary();
    let expected_tag84 = expected_dict.get("84").ok_or_else(|| {
        RuntimeError::new(
            "portable Styles validation",
            "canonical MakerApple tag 84 dictionary is missing",
        )
    })?;
    let facts = xdremux_heif::validate_portable_styles_and_texture_heif(&bytes, expected_tag84)
        .map_err(|error| RuntimeError::external("portable Styles validation", error))?;
    Ok(PortableStylesValidationReport {
        input: input.to_path_buf(),
        evidence_class: xdremux_engine::VerificationEvidenceClass::PortableStructural.as_str(),
        has_styles_metadata: facts.has_styles_metadata,
        has_texture_metadata: facts.has_texture_metadata,
        linear_thumbnail_width: facts.linear_thumbnail_width,
        linear_thumbnail_height: facts.linear_thumbnail_height,
        styles_semantic_roles: facts
            .styles_semantic_roles
            .into_iter()
            .map(xdremux_heif::AppleSemanticMatteRole::auxiliary_type)
            .collect(),
        texture_aux_count: facts.texture_aux_count,
        maker_apple_tag25_flags: facts.maker_apple.image_processing_flags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_registered_mappings_are_reported_without_blocking_reconstruction() {
        let metadata = xdremux_metadata::RegisteredHdrMetadata {
            static_metadata: None,
            dynamic_metadata: None,
            mapping_extension: Some(xdremux_metadata::RegisteredMappingExtension {
                base: Some(xdremux_metadata::RegisteredMapping::Disabled),
                combined: Some(xdremux_metadata::RegisteredMapping::Disabled),
            }),
        };
        require_supported_mapping(Some(&metadata)).unwrap();
        assert!(!metadata.has_enabled_mapping());
        let report = registered_report(&metadata);
        assert_eq!(report.base_mapping, "disabled");
        assert_eq!(report.combined_mapping, "disabled");
        assert_eq!(report.dynamic_metadata, "not-present");
    }

    #[test]
    fn chroma_names_are_stable_machine_values() {
        assert_eq!(chroma_sampling_name(ChromaSampling::Mono400), "4:0:0");
        assert_eq!(chroma_sampling_name(ChromaSampling::Yuv420), "4:2:0");
        assert_eq!(chroma_sampling_name(ChromaSampling::Yuv422), "4:2:2");
        assert_eq!(chroma_sampling_name(ChromaSampling::Yuv444), "4:4:4");
    }
}
