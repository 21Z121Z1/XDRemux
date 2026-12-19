//! B-conservative for the measured, full-size OPPO CFA + ISO JPEG layout.
//! Coordinates stay in coded order until the display-oriented Vision boundary.
mod fit;
mod profile;
mod registration;

pub use fit::{fit_guides, regularize_key, residual_codes, GuideFit, LearnedPair};
pub use profile::CameraProfile;

use xdremux_format::{dng::Directory, dual_jpeg::index_dual_layer_jpeg};
use xdremux_metadata::{
    identify_sdr_color_space, parse_ultrahdr_gain_map_metadata, SdrColorSpace,
    UltraHdrGainMapMetadata,
};

pub type Result<T> = std::result::Result<T, String>;
pub type Rgb = [f32; 3];
pub const WIDTH: usize = 720;
pub const HEIGHT: usize = 540;
pub const LEARN_WIDTH: usize = 256;
pub const LEARN_HEIGHT: usize = 192;
const PIXELS: usize = WIDTH * HEIGHT;
const SHARE: f32 = 0.15;
const Y: Rgb = [0.22897456, 0.69173855, 0.07928691];
fn luma(p: Rgb) -> f32 {
    p[0] * Y[0] + p[1] * Y[1] + p[2] * Y[2]
}
fn finite(rgb: &[Rgb], count: usize) -> bool {
    rgb.len() == count && rgb.as_flattened().iter().all(|v| v.is_finite())
}
fn quantile(values: &mut [f32], q: f32) -> f32 {
    let i = (values.len() - 1) as f32 * q;
    let j = i as usize;
    let (_, value, tail) = values.select_nth_unstable_by(j, f32::total_cmp);
    let t = i - j as f32;
    if t == 0. {
        *value
    } else {
        *value + t * (tail.iter().copied().fold(f32::INFINITY, f32::min) - *value)
    }
}

pub fn display_codes(pixels: &[Rgb]) -> Vec<Rgb> {
    pixels
        .iter()
        .map(|p| p.map(|v| super::apple_photographic_styles::srgb_encode(v.into()) as f32))
        .collect()
}

/// The DNG producer uses the version-15 schema with both optional flags off.
pub fn property_list(request: &crate::AppleStylePropertyListRequest<'_>) -> Result<Vec<u8>> {
    use super::apple_photographic_styles::{serialize_binary_plist, style_properties, PlistValue};
    let mut fields = style_properties(request).map_err(err)?;
    fields.insert("l".into(), PlistValue::Bool(false));
    serialize_binary_plist(PlistValue::Dictionary(fields)).map_err(err)
}

pub struct DngPlan<'a> {
    pub primary: &'a [u8],
    pub gain: &'a [u8],
    pub metadata: UltraHdrGainMapMetadata,
    pub alternate_icc: Option<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub orientation: u8,
    pub profile: CameraProfile,
}

impl DngPlan<'_> {
    pub fn delta_size(&self) -> (u32, u32) {
        if self.width > 5760 || self.height > 4320 {
            (5760, 4320)
        } else {
            (self.width, self.height)
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn plan(data: &[u8]) -> Result<DngPlan<'_>> {
    let root = Directory::root(data).map_err(err)?;
    if root.bytes(50706).map_err(err)? != [1, 4, 0, 0]
        || root.bytes(271).map_err(err)? != b"OPPO\0"
        || root.bytes(272).map_err(err)? != b"OPPO Find X9 Ultra\0"
    {
        return Err("expected an OPPO Find X9 Ultra DNG 1.4".into());
    }
    let raw = root.sub_ifd().map_err(err)?;
    let width = raw.integer(256).map_err(err)?;
    let height = raw.integer(257).map_err(err)?;
    let orientation = root.integer(274).map_err(err)?;
    if !(720..=8192).contains(&width)
        || !(540..=6144).contains(&height)
        || width % 2 != 0
        || height % 2 != 0
        || (3 * width).abs_diff(4 * height) > width / 64
        || !matches!(orientation, 1 | 6)
        || root.integer(256).map_err(err)? != width
        || root.integer(257).map_err(err)? != height
        || root.integer(259).map_err(err)? != 7
        || root.integer(262).map_err(err)? != 6
        || raw.integer(262).map_err(err)? != 32803
        || raw.integer(258).map_err(err)? != 16
        || raw.integer(259).map_err(err)? != 7
        || raw.integer(277).map_err(err)? != 1
        || raw.numbers::<2>(33421).map_err(err)? != [2., 2.]
        || raw.bytes(33422).map_err(err)? != [2, 1, 1, 0]
        || raw.bytes(50710).map_err(err)? != [0, 1, 2]
        || raw.integer(50711).map_err(err)? != 1
        || raw.numbers::<2>(50713).map_err(err)? != [2., 2.]
        || raw.numbers::<4>(50714).map_err(err)? != [0.; 4]
        || raw.integer(50717).map_err(err)? != 65535
        || raw.has(50712)
    {
        return Err("unsupported CFA levels, geometry, orientation or compression".into());
    }
    let jpeg = root.preview_strip().map_err(err)?;
    let index = index_dual_layer_jpeg(jpeg).map_err(err)?;
    let base = &index.base.frame;
    let gm = &index.gain_map.frame;
    if !index.base_has_iso_declaration
        || !index.gain_map_has_iso_parameters
        || (u32::from(base.width), u32::from(base.height)) != (width, height)
        || (u32::from(gm.width) * 2, u32::from(gm.height) * 2) != (width, height)
        || base.precision != 8
        || base.component_count() != 3
        || gm.precision != 8
        || !matches!(gm.component_count(), 1 | 3)
    {
        return Err("expected a full-size MPF JPEG with a half-size ISO Gain Map".into());
    }
    let primary = &jpeg[index.base.range.clone()];
    let gain = &jpeg[index.gain_map.range.clone()];
    let exif = xdremux_format::jpeg_exif_tiff(primary)
        .map_err(err)?
        .ok_or("missing preview Exif")?;
    let icc = index
        .base
        .icc_profile(jpeg)
        .map_err(err)?
        .ok_or("missing preview ICC")?;
    if xdremux_format::exif::read_tiff_orientation_value(&exif).map_err(err)?
        != Some(orientation as u16)
        || identify_sdr_color_space(Some(&icc), None).map_err(err)? != SdrColorSpace::DisplayP3
    {
        return Err("preview orientation or Display P3 binding is inconsistent".into());
    }
    let metadata = parse_ultrahdr_gain_map_metadata(gain)
        .map_err(err)?
        .ok_or("missing ISO metadata")?;
    if !metadata.uses_iso_colorimetry
        || !metadata.use_base_color_space
        || metadata.hdr_capacity_max <= metadata.hdr_capacity_min
        || metadata.channel_count != 1
    {
        return Err("expected a base-space SDR to HDR ISO Gain Map with one parameter set".into());
    }
    let alternate_icc = index.gain_map.icc_profile(jpeg).map_err(err)?;
    if let Some(icc) = &alternate_icc {
        xdremux_metadata::validate_iso_alternate_icc(icc, true).map_err(err)?;
    }
    Ok(DngPlan {
        primary,
        gain,
        metadata,
        alternate_icc,
        width,
        height,
        orientation: orientation as u8,
        profile: CameraProfile::read(&root)?,
    })
}

/// Reduce a validated, block-averaged camera raster to the common coded guide.
pub fn resize_camera(data: &[Rgb], width: usize, height: usize) -> Result<Vec<Rgb>> {
    if !(1..=1024).contains(&width) || !(1..=768).contains(&height) || !finite(data, width * height)
    {
        return Err("invalid reduced camera raster".into());
    }
    Ok(fit::resize(data, width, height, WIDTH, HEIGHT))
}
