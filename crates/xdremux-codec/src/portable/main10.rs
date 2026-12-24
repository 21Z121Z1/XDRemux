//! In-process Main10 4:2:0 Apple Log Linear Thumbnail HEVC encoder using
//! `libheif` + multi-lib (8+10-bit) `x265` with zero external `ffmpeg` dependency.

use libheif_rs::{
    Channel, Chroma, ColorSpace, CompressionFormat, EncoderParameterValue, EncoderQuality,
    HeifContext, Image,
};
use xdremux_format::{hvcc_vui_color, parse_hvcc_profile, ChromaSampling, HevcVuiColor};

use super::libheif::checked_libheif;
use crate::{CodecError, EncodedHevcResource, LibHeifProvider, Result};

const EXPECTED_LINEAR_THUMBNAIL_VUI: HevcVuiColor = HevcVuiColor {
    full_range: false,
    primaries: 1,
    transfer: 1,
    matrix: 6,
};

/// Convert tightly packed RGB16LE Apple Log samples (`width * height * 6`) to
/// 10-bit limited-range YCbCr 4:2:0 planes using exact BT.601 / SMPTE-170M
/// matrix coefficients (`Kr = 0.299`, `Kg = 0.587`, `Kb = 0.114`) with 2x2
/// box-filtered chroma subsampling.
fn rgb16le_to_yuv420p10_limited_bt601(
    width: usize,
    height: usize,
    rgb16_le: &[u8],
) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let chroma_w = width / 2;
    let chroma_h = height / 2;
    let mut y_plane = vec![0_u16; width * height];
    let mut cb_plane = vec![0_u16; chroma_w * chroma_h];
    let mut cr_plane = vec![0_u16; chroma_w * chroma_h];

    let sample_rgb = |x: usize, y: usize| -> (f64, f64, f64) {
        let base = (y * width + x) * 6;
        let r = f64::from(u16::from_le_bytes([rgb16_le[base], rgb16_le[base + 1]])) / 65_535.0;
        let g = f64::from(u16::from_le_bytes([rgb16_le[base + 2], rgb16_le[base + 3]])) / 65_535.0;
        let b = f64::from(u16::from_le_bytes([rgb16_le[base + 4], rgb16_le[base + 5]])) / 65_535.0;
        (r, g, b)
    };

    for cy in 0..chroma_h {
        for cx in 0..chroma_w {
            let mut r_sum = 0.0_f64;
            let mut g_sum = 0.0_f64;
            let mut b_sum = 0.0_f64;
            for dy in 0..2 {
                let y = cy * 2 + dy;
                for dx in 0..2 {
                    let x = cx * 2 + dx;
                    let (r, g, b) = sample_rgb(x, y);
                    r_sum += r;
                    g_sum += g;
                    b_sum += b;
                    let y_norm = 0.299 * r + 0.587 * g + 0.114 * b;
                    let y10 = (64.0 + 876.0 * y_norm).round().clamp(64.0, 940.0) as u16;
                    y_plane[y * width + x] = y10;
                }
            }
            let r = r_sum * 0.25;
            let g = g_sum * 0.25;
            let b = b_sum * 0.25;
            let y_norm = 0.299 * r + 0.587 * g + 0.114 * b;
            let cb_norm = (b - y_norm) / 1.772;
            let cr_norm = (r - y_norm) / 1.402;
            cb_plane[cy * chroma_w + cx] =
                (512.0 + 896.0 * cb_norm).round().clamp(64.0, 960.0) as u16;
            cr_plane[cy * chroma_w + cx] =
                (512.0 + 896.0 * cr_norm).round().clamp(64.0, 960.0) as u16;
        }
    }

    (y_plane, cb_plane, cr_plane)
}

fn write_u16_plane(
    dest: &mut [u8],
    stride: usize,
    width: usize,
    height: usize,
    src: &[u16],
) -> Result<()> {
    let row_bytes = width
        .checked_mul(2)
        .ok_or_else(|| CodecError::invalid("10-bit plane row byte width overflows"))?;
    for y in 0..height {
        let dest_start = y
            .checked_mul(stride)
            .ok_or_else(|| CodecError::invalid("10-bit plane stride offset overflows"))?;
        let dest_row = dest
            .get_mut(dest_start..dest_start + row_bytes)
            .ok_or_else(|| CodecError::invalid("10-bit plane destination buffer is truncated"))?;
        let src_row = &src[y * width..(y + 1) * width];
        for (x, &sample) in src_row.iter().enumerate() {
            dest_row[x * 2..x * 2 + 2].copy_from_slice(&sample.to_le_bytes());
        }
    }
    Ok(())
}

impl LibHeifProvider {
    /// Encode tightly packed Apple Log RGB16LE codes into a single-frame
    /// Main10 4:2:0 HEVC Linear Thumbnail (`full_range=false`, primaries=1,
    /// transfer=1, matrix=6) purely in-process via `libheif` + 10-bit `x265`.
    ///
    /// Fails closed if the host `libheif`/`x265` build lacks 10-bit Main10
    /// support or emits non-conforming VUI / profile metadata.
    pub fn encode_main10_linear_thumbnail(
        &self,
        width: u32,
        height: u32,
        rgb16_le: &[u8],
        quality: u8,
    ) -> Result<EncodedHevcResource> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(CodecError::invalid(
                "Main10 4:2:0 Linear Thumbnail requires positive even dimensions",
            ));
        }
        if quality > 100 {
            return Err(CodecError::invalid(
                "Main10 Linear Thumbnail quality must be in 0..=100",
            ));
        }
        let w = usize::try_from(width)
            .map_err(|_| CodecError::invalid("Linear Thumbnail width exceeds usize"))?;
        let h = usize::try_from(height)
            .map_err(|_| CodecError::invalid("Linear Thumbnail height exceeds usize"))?;
        let expected_bytes = w
            .checked_mul(h)
            .and_then(|pixels| pixels.checked_mul(6))
            .ok_or_else(|| CodecError::invalid("Linear Thumbnail RGB16 buffer overflows"))?;
        if rgb16_le.len() != expected_bytes {
            return Err(CodecError::invalid(format!(
                "Linear Thumbnail RGB16 input has {} bytes; expected {expected_bytes}",
                rgb16_le.len()
            )));
        }

        let (y_plane, cb_plane, cr_plane) = rgb16le_to_yuv420p10_limited_bt601(w, h, rgb16_le);
        let cw = width / 2;
        let ch = height / 2;

        let lib = checked_libheif()?;
        let mut image = Image::new(width, height, ColorSpace::YCbCr(Chroma::C420))
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Y, width, height, 10)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cb, cw, ch, 10)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cr, cw, ch, 10)
            .map_err(CodecError::libheif)?;

        {
            let planes = image.planes_mut();
            let y_out = planes
                .y
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Y plane"))?;
            let cb_out = planes
                .cb
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Cb plane"))?;
            let cr_out = planes
                .cr
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Cr plane"))?;
            write_u16_plane(y_out.data, y_out.stride, w, h, &y_plane)?;
            write_u16_plane(
                cb_out.data,
                cb_out.stride,
                cw as usize,
                ch as usize,
                &cb_plane,
            )?;
            write_u16_plane(
                cr_out.data,
                cr_out.stride,
                cw as usize,
                ch as usize,
                &cr_plane,
            )?;
        }

        let mut encoder = lib
            .encoder_for_format(CompressionFormat::Hevc)
            .map_err(CodecError::libheif)?;
        encoder
            .set_quality(EncoderQuality::Lossy(quality))
            .map_err(CodecError::libheif)?;
        if encoder
            .parameters_names()
            .iter()
            .any(|name| name == "chroma")
        {
            encoder
                .set_parameter_value("chroma", EncoderParameterValue::String("420".to_owned()))
                .map_err(CodecError::libheif)?;
        }
        // Pass exact VUI & Main10 settings directly through libheif's x265
        // parameter bridge (`x265:*`) so hvcC carries Main10 4:2:0 with
        // limited-range BT.709 primaries/transfer and SMPTE-170M matrix.
        for (key, value) in [
            ("x265:range", "limited"),
            ("x265:colorprim", "bt709"),
            ("x265:transfer", "bt709"),
            ("x265:colormatrix", "smpte170m"),
        ] {
            encoder
                .set_parameter_value(key, EncoderParameterValue::String(value.to_owned()))
                .map_err(CodecError::libheif)?;
        }

        let mut context = HeifContext::new().map_err(CodecError::libheif)?;
        context
            .encode_image(&image, &mut encoder, None)
            .map_err(|error| {
                CodecError::unsupported(format!(
                    "in-process 10-bit Main10 HEVC encoding failed (host libheif/x265 may lack 10-bit support): {error}"
                ))
            })?;
        let encoded = context.write_to_bytes().map_err(CodecError::libheif)?;
        let resource = self.extract_primary_hevc_resource(&encoded)?;

        // Fail closed unless the emitted hvcC matches the exact Apple Linear
        // Thumbnail Main10 4:2:0 + limited-range BT.709/SMPTE-170M contract.
        let profile = parse_hvcc_profile(&resource.hvcc).map_err(|error| {
            CodecError::invalid(format!("Main10 Linear Thumbnail hvcC is invalid: {error}"))
        })?;
        let vui = hvcc_vui_color(&resource.hvcc).map_err(|error| {
            CodecError::invalid(format!(
                "Main10 Linear Thumbnail hvcC VUI is invalid: {error}"
            ))
        })?;
        if !matches!(profile.general_profile_idc, 2 | 4)
            || profile.chroma_sampling != ChromaSampling::Yuv420
            || profile.luma_bit_depth != 10
            || profile.chroma_bit_depth != 10
        {
            return Err(CodecError::unsupported(format!(
                "host libheif/x265 did not emit 10-bit Main10 4:2:0 HEVC (got profile_idc={}, chroma={:?}, luma={}b, chroma={}b); install or build multi-lib 8+10-bit x265",
                profile.general_profile_idc,
                profile.chroma_sampling,
                profile.luma_bit_depth,
                profile.chroma_bit_depth
            )));
        }
        if vui != Some(EXPECTED_LINEAR_THUMBNAIL_VUI) {
            return Err(CodecError::unsupported(format!(
                "Main10 Linear Thumbnail VUI mismatch: expected {EXPECTED_LINEAR_THUMBNAIL_VUI:?}, got {vui:?}"
            )));
        }
        Ok(resource)
    }

    /// Probe whether the linked `libheif` + `x265` runtime supports in-process
    /// 10-bit Main10 4:2:0 encoding with exact BT.709/SMPTE-170M VUI.
    pub fn supports_main10_hevc_encode(&self) -> bool {
        let probe_rgb16 = vec![0x80_u8; 16 * 16 * 6];
        self.encode_main10_linear_thumbnail(16, 16, &probe_rgb16, 85)
            .is_ok()
    }

    /// Encode tightly packed RGB16LE video Apple Log codes into one Main10 4:2:0
    /// HEVC IDR sample with BT.2020 matrix/primaries and BT.709 transfer VUI
    /// (matching VideoToolbox's Live Photo video Linear Thumbnail configuration).
    pub fn encode_main10_video_log_frame(
        &self,
        width: u32,
        height: u32,
        rgb16_le: &[u8],
        quality: u8,
    ) -> Result<EncodedHevcResource> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(CodecError::invalid(
                "Main10 4:2:0 video frame requires positive even dimensions",
            ));
        }
        if quality > 100 {
            return Err(CodecError::invalid(
                "Main10 video quality must be in 0..=100",
            ));
        }
        let w = usize::try_from(width)
            .map_err(|_| CodecError::invalid("video frame width exceeds usize"))?;
        let h = usize::try_from(height)
            .map_err(|_| CodecError::invalid("video frame height exceeds usize"))?;
        let expected_bytes = w
            .checked_mul(h)
            .and_then(|pixels| pixels.checked_mul(6))
            .ok_or_else(|| CodecError::invalid("video RGB16 buffer overflows"))?;
        if rgb16_le.len() != expected_bytes {
            return Err(CodecError::invalid(format!(
                "video RGB16 input has {} bytes; expected {expected_bytes}",
                rgb16_le.len()
            )));
        }

        // Convert RGB16LE to 10-bit limited-range YCbCr 4:2:0 using exact BT.2020 NCL matrix.
        let cw = w / 2;
        let ch = h / 2;
        let mut y_plane = vec![0_u16; w * h];
        let mut cb_plane = vec![0_u16; cw * ch];
        let mut cr_plane = vec![0_u16; cw * ch];
        let sample_rgb = |x: usize, y: usize| -> (f64, f64, f64) {
            let base = (y * w + x) * 6;
            let r = f64::from(u16::from_le_bytes([rgb16_le[base], rgb16_le[base + 1]])) / 65_535.0;
            let g =
                f64::from(u16::from_le_bytes([rgb16_le[base + 2], rgb16_le[base + 3]])) / 65_535.0;
            let b =
                f64::from(u16::from_le_bytes([rgb16_le[base + 4], rgb16_le[base + 5]])) / 65_535.0;
            (r, g, b)
        };
        for cy in 0..ch {
            for cx in 0..cw {
                let (mut rs, mut gs, mut bs) = (0.0_f64, 0.0_f64, 0.0_f64);
                for dy in 0..2 {
                    let y = cy * 2 + dy;
                    for dx in 0..2 {
                        let x = cx * 2 + dx;
                        let (r, g, b) = sample_rgb(x, y);
                        rs += r;
                        gs += g;
                        bs += b;
                        let yn = 0.2627 * r + 0.6780 * g + 0.0593 * b;
                        y_plane[y * w + x] = (64.0 + 876.0 * yn).round().clamp(64.0, 940.0) as u16;
                    }
                }
                let (r, g, b) = (rs * 0.25, gs * 0.25, bs * 0.25);
                let yn = 0.2627 * r + 0.6780 * g + 0.0593 * b;
                let cb = (b - yn) / 1.8814;
                let cr = (r - yn) / 1.4746;
                cb_plane[cy * cw + cx] = (512.0 + 896.0 * cb).round().clamp(64.0, 960.0) as u16;
                cr_plane[cy * cw + cx] = (512.0 + 896.0 * cr).round().clamp(64.0, 960.0) as u16;
            }
        }

        let lib = checked_libheif()?;
        let mut image = Image::new(width, height, ColorSpace::YCbCr(Chroma::C420))
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Y, width, height, 10)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cb, width / 2, height / 2, 10)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cr, width / 2, height / 2, 10)
            .map_err(CodecError::libheif)?;
        {
            let planes = image.planes_mut();
            let y_out = planes
                .y
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Y plane"))?;
            let cb_out = planes
                .cb
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Cb plane"))?;
            let cr_out = planes
                .cr
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 10-bit Cr plane"))?;
            write_u16_plane(y_out.data, y_out.stride, w, h, &y_plane)?;
            write_u16_plane(cb_out.data, cb_out.stride, cw, ch, &cb_plane)?;
            write_u16_plane(cr_out.data, cr_out.stride, cw, ch, &cr_plane)?;
        }

        let mut encoder = lib
            .encoder_for_format(CompressionFormat::Hevc)
            .map_err(CodecError::libheif)?;
        encoder
            .set_quality(EncoderQuality::Lossy(quality))
            .map_err(CodecError::libheif)?;
        if encoder.parameters_names().iter().any(|n| n == "chroma") {
            encoder
                .set_parameter_value("chroma", EncoderParameterValue::String("420".to_owned()))
                .map_err(CodecError::libheif)?;
        }
        for (key, value) in [
            ("x265:range", "limited"),
            ("x265:colorprim", "bt2020"),
            ("x265:transfer", "bt709"),
            ("x265:colormatrix", "bt2020nc"),
        ] {
            encoder
                .set_parameter_value(key, EncoderParameterValue::String(value.to_owned()))
                .map_err(CodecError::libheif)?;
        }
        let mut context = HeifContext::new().map_err(CodecError::libheif)?;
        context
            .encode_image(&image, &mut encoder, None)
            .map_err(|error| {
                CodecError::unsupported(format!(
                    "in-process Main10 video Log encode failed: {error}"
                ))
            })?;
        let encoded = context.write_to_bytes().map_err(CodecError::libheif)?;
        let resource = self.extract_primary_hevc_resource(&encoded)?;
        let profile = parse_hvcc_profile(&resource.hvcc)
            .map_err(|e| CodecError::invalid(format!("video Main10 hvcC invalid: {e}")))?;
        if profile.chroma_sampling != ChromaSampling::Yuv420
            || profile.luma_bit_depth != 10
            || profile.chroma_bit_depth != 10
        {
            return Err(CodecError::unsupported(
                "host libheif/x265 did not emit 10-bit Main10 4:2:0 HEVC for video frame",
            ));
        }
        Ok(resource)
    }

    /// Encode a single 8-bit full-range L8 semantic matte plane into an 8-bit
    /// HEVC 4:2:0 IDR sample (neutral chroma `128`, full-range luma) in-process
    /// via `libheif` + `x265` for Portable Live Photo auxiliary matte tracks.
    pub fn encode_hevc_l8_matte_frame(
        &self,
        width: u32,
        height: u32,
        l8: &[u8],
        quality: u8,
    ) -> Result<EncodedHevcResource> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(CodecError::invalid(
                "HEVC matte frame requires positive even dimensions",
            ));
        }
        let w =
            usize::try_from(width).map_err(|_| CodecError::invalid("matte width exceeds usize"))?;
        let h = usize::try_from(height)
            .map_err(|_| CodecError::invalid("matte height exceeds usize"))?;
        let expected = w
            .checked_mul(h)
            .ok_or_else(|| CodecError::invalid("matte buffer size overflows"))?;
        if l8.len() != expected {
            return Err(CodecError::invalid(format!(
                "matte L8 buffer has {} bytes; expected {expected}",
                l8.len()
            )));
        }
        let cw = width / 2;
        let ch = height / 2;
        let lib = checked_libheif()?;
        let mut image = Image::new(width, height, ColorSpace::YCbCr(Chroma::C420))
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Y, width, height, 8)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cb, cw, ch, 8)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Cr, cw, ch, 8)
            .map_err(CodecError::libheif)?;
        {
            let planes = image.planes_mut();
            let y_out = planes
                .y
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 8-bit Y plane"))?;
            let cb_out = planes
                .cb
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 8-bit Cb plane"))?;
            let cr_out = planes
                .cr
                .ok_or_else(|| CodecError::invalid("libheif did not allocate 8-bit Cr plane"))?;
            for y in 0..h {
                let dst_start = y * y_out.stride;
                y_out.data[dst_start..dst_start + w].copy_from_slice(&l8[y * w..(y + 1) * w]);
            }
            cb_out.data.fill(128);
            cr_out.data.fill(128);
        }
        let mut encoder = lib
            .encoder_for_format(CompressionFormat::Hevc)
            .map_err(CodecError::libheif)?;
        encoder
            .set_quality(EncoderQuality::Lossy(quality.min(100)))
            .map_err(CodecError::libheif)?;
        if encoder.parameters_names().iter().any(|n| n == "chroma") {
            encoder
                .set_parameter_value("chroma", EncoderParameterValue::String("420".to_owned()))
                .map_err(CodecError::libheif)?;
        }
        let _ = encoder.set_parameter_value(
            "x265:range",
            EncoderParameterValue::String("full".to_owned()),
        );
        let mut context = HeifContext::new().map_err(CodecError::libheif)?;
        context
            .encode_image(&image, &mut encoder, None)
            .map_err(CodecError::libheif)?;
        let encoded = context.write_to_bytes().map_err(CodecError::libheif)?;
        self.extract_primary_hevc_resource(&encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_in_process_main10_420_linear_thumbnail_with_exact_vui_and_profile() {
        let (width, height) = (64_u32, 48_u32);
        let mut rgb16 = Vec::with_capacity((width * height * 6) as usize);
        for y in 0..height {
            for x in 0..width {
                let r = ((x as f64 / (width - 1) as f64) * 58_000.0 + 3_000.0) as u16;
                let g = ((y as f64 / (height - 1) as f64) * 58_000.0 + 3_000.0) as u16;
                let b = (32_000_u16).wrapping_add((x as u16) * 200);
                rgb16.extend_from_slice(&r.to_le_bytes());
                rgb16.extend_from_slice(&g.to_le_bytes());
                rgb16.extend_from_slice(&b.to_le_bytes());
            }
        }

        let provider = LibHeifProvider::new();
        let encoded = provider
            .encode_main10_linear_thumbnail(width, height, &rgb16, 90)
            .expect("host libheif + multi-lib x265 must encode 10-bit Main10 4:2:0");
        assert!(provider.supports_main10_hevc_encode());
        assert_eq!((encoded.width, encoded.height), (width, height));
        assert!(!encoded.payload.is_empty());

        let profile = parse_hvcc_profile(&encoded.hvcc).unwrap();
        assert!(matches!(profile.general_profile_idc, 2 | 4));
        assert_eq!(profile.chroma_sampling, ChromaSampling::Yuv420);
        assert_eq!(profile.luma_bit_depth, 10);
        assert_eq!(profile.chroma_bit_depth, 10);
        assert_eq!(
            hvcc_vui_color(&encoded.hvcc).unwrap(),
            Some(EXPECTED_LINEAR_THUMBNAIL_VUI)
        );
    }

    #[test]
    fn main10_encoder_rejects_odd_dimensions_and_mismatched_buffer() {
        let provider = LibHeifProvider::new();
        assert!(provider
            .encode_main10_linear_thumbnail(17, 16, &vec![0_u8; 17 * 16 * 6], 85)
            .is_err());
        assert!(provider
            .encode_main10_linear_thumbnail(16, 16, &[0_u8; 10], 85)
            .is_err());
    }

    #[test]
    fn encodes_in_process_video_log_main10_and_l8_matte_frames() {
        let (w, h) = (64_u32, 48_u32);
        let mut rgb16 = Vec::with_capacity((w * h * 6) as usize);
        let mut l8 = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x as f64 / (w - 1) as f64) * 52_000.0 + 4_000.0) as u16;
                let g = ((y as f64 / (h - 1) as f64) * 52_000.0 + 4_000.0) as u16;
                let b = 28_000_u16;
                rgb16.extend_from_slice(&r.to_le_bytes());
                rgb16.extend_from_slice(&g.to_le_bytes());
                rgb16.extend_from_slice(&b.to_le_bytes());
                l8.push(if x > w / 3 && x < 2 * w / 3 { 240 } else { 0 });
            }
        }
        let provider = LibHeifProvider::new();
        let video_log = provider
            .encode_main10_video_log_frame(w, h, &rgb16, 85)
            .expect("Main10 video Log frame should encode");
        assert_eq!((video_log.width, video_log.height), (w, h));
        assert!(!video_log.payload.is_empty());
        let log_profile = parse_hvcc_profile(&video_log.hvcc).unwrap();
        assert_eq!(log_profile.chroma_sampling, ChromaSampling::Yuv420);
        assert_eq!(log_profile.luma_bit_depth, 10);
        assert_eq!(log_profile.chroma_bit_depth, 10);

        let matte = provider
            .encode_hevc_l8_matte_frame(w, h, &l8, 85)
            .expect("8-bit L8 matte frame should encode");
        assert_eq!((matte.width, matte.height), (w, h));
        assert!(!matte.payload.is_empty());
        let matte_profile = parse_hvcc_profile(&matte.hvcc).unwrap();
        assert_eq!(matte_profile.chroma_sampling, ChromaSampling::Yuv420);
        assert_eq!(matte_profile.luma_bit_depth, 8);
    }
}
