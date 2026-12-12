use super::libheif::checked_libheif;
use crate::{CodecError, EncodedHevcResource, LibHeifProvider, Result};
use libheif_rs::{
    Channel, ColorPrimaries, ColorProfileNCLX, ColorSpace, CompressionFormat,
    EncoderParameterValue, EncoderQuality, HeifContext, Image, RgbChroma,
};
use xdremux_format::{parse_hvcc_profile, ChromaSampling};

impl LibHeifProvider {
    /// Keep the entire spatial residual in a single Main10 item. Interpolate
    /// directly into the encoder plane without a full-size float scratch file.
    pub fn encode_style_delta(
        &self,
        rgb: &[[f32; 3]],
        size: (u32, u32),
    ) -> Result<EncodedHevcResource> {
        let (w, h) = size;
        let encoded = encode_delta_image(rgb, size)?;
        let resource = self.extract_primary_hevc_resource(&encoded)?;
        let info = parse_hvcc_profile(&resource.hvcc).map_err(CodecError::libheif)?;
        if resource.width != w
            || resource.height != h
            || info.chroma_sampling != ChromaSampling::Yuv420
            || info.luma_bit_depth != 10
            || info.chroma_bit_depth != 10
        {
            return Err(CodecError::invalid(
                "Style Delta encoder did not preserve Main10 4:2:0 geometry",
            ));
        }
        Ok(resource)
    }
}

fn encode_delta_image(rgb: &[[f32; 3]], size: (u32, u32)) -> Result<Vec<u8>> {
    let (w, h) = size;
    let (sw, sh) = (
        xdremux_engine::dng_styles::LEARN_WIDTH,
        xdremux_engine::dng_styles::LEARN_HEIGHT,
    );
    if w == 0
        || h == 0
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
        || w > 5760
        || h > 4320
        || rgb.len() != sw * sh
        || rgb
            .as_flattened()
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
    {
        return Err(CodecError::invalid(
            "invalid spatial Style Delta samples or geometry",
        ));
    }
    let lib = checked_libheif()?;
    let mut image =
        Image::new(w, h, ColorSpace::Rgb(RgbChroma::HdrRgbLe)).map_err(CodecError::libheif)?;
    image
        .create_plane(Channel::Interleaved, w, h, 10)
        .map_err(CodecError::libheif)?;
    let plane = image
        .planes_mut()
        .interleaved
        .ok_or_else(|| CodecError::invalid("missing Main10 plane"))?;
    let axis = |i: usize, n: usize, m: u32| {
        let v = ((i as f32 + 0.5) * n as f32 / m as f32 - 0.5).clamp(0., (n - 1) as f32);
        (v as usize, (v as usize + 1).min(n - 1), v.fract())
    };
    let columns: Vec<_> = (0..w as usize).map(|i| axis(i, sw, w)).collect();
    for j in 0..h as usize {
        let (y0, y1, fy) = axis(j, sh, h);
        for (i, &(x0, x1, fx)) in columns.iter().enumerate() {
            for k in 0..3 {
                let row = |y: usize| rgb[y * sw + x0][k] * (1. - fx) + rgb[y * sw + x1][k] * fx;
                let code = ((row(y0) * (1. - fy) + row(y1) * fy) * 1023.).round_ties_even() as u16;
                let p = j * plane.stride + i * 6 + k * 2;
                plane.data[p..p + 2].copy_from_slice(&code.to_le_bytes());
            }
        }
    }
    let mut color = ColorProfileNCLX::new()
        .ok_or_else(|| CodecError::invalid("cannot allocate Main10 color profile"))?;
    color.set_color_primaries(ColorPrimaries::SMPTE_EG_432_1);
    image
        .set_color_profile_nclx(&color)
        .map_err(CodecError::libheif)?;
    let mut encoder = lib
        .encoder_for_format(CompressionFormat::Hevc)
        .map_err(CodecError::libheif)?;
    encoder
        .set_quality(EncoderQuality::Lossy(95))
        .map_err(CodecError::libheif)?;
    encoder
        .set_parameter_value("chroma", EncoderParameterValue::String("420".into()))
        .map_err(CodecError::libheif)?;
    let mut context = HeifContext::new().map_err(CodecError::libheif)?;
    context
        .encode_image(&image, &mut encoder, None)
        .map_err(CodecError::libheif)?;
    context.write_to_bytes().map_err(CodecError::libheif)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spatial_residual_is_main10_and_depends_on_its_input() {
        let codec = LibHeifProvider::new();
        let mut input = vec![[0.5; 3]; 256 * 192];
        assert!(codec.encode_style_delta(&input, (255, 192)).is_err());
        input[..256 * 96].fill([0.48, 0.49, 0.52]);
        let resource = codec.encode_style_delta(&input, (512, 384)).unwrap();
        assert_eq!((resource.width, resource.height), (512, 384));
        let image = encode_delta_image(&input, (512, 384)).unwrap();
        let id = xdremux_heif::primary_image_item_id(&image).unwrap();
        let decoded = codec.decode_coded_item_normalized(&image, id, 3).unwrap();
        assert_eq!(decoded.bit_depth, 10);
        for y in [64, 320] {
            let actual = decoded.samples.as_chunks::<3>().0[512 * y + 256];
            let expected = input[256 * (y / 2) + 128];
            for (a, b) in actual.iter().zip(expected) {
                assert!((a - b).abs() < 0.005, "{actual:?} vs {expected:?}");
            }
        }
        input[0][0] = f32::NAN;
        assert!(codec.encode_style_delta(&input, (256, 192)).is_err());
    }
}
