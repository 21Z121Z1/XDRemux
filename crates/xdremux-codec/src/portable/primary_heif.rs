use libheif_rs::{
    color_profile_types, Channel, ColorProfileRaw, ColorSpace, CompressionFormat,
    EncoderParameterValue, EncoderQuality, EncodingOptions, HeifContext, Image, ImageOrientation,
    RgbChroma,
};
use xdremux_format::Orientation;

use super::libheif::checked_libheif;
use crate::{
    CodecError, LibHeifProvider, PrimaryHeifEncodeRequest, Raster8, RasterPixelFormat, Result,
};

// Little CMS generated IEC 61966-2-1 sRGB profile. Untagged JPEG RGB defaults
// to sRGB (ISO 21496-1 C.4.4); tmap base items must carry a colr property.
const SRGB_ICC: &[u8] = include_bytes!("srgb.icc");

impl LibHeifProvider {
    /// Encode a monochrome L8 auxiliary raster as a standalone lossless HEIF
    /// carrier. The caller assigns the auxiliary type and item relationships.
    pub fn encode_lossless_matte_heif(&self, raster: &Raster8) -> Result<Vec<u8>> {
        raster.validate()?;
        if raster.format != RasterPixelFormat::Mono8 {
            return Err(CodecError::invalid("matte encoding requires an L8 raster"));
        }

        let lib = checked_libheif()?;
        let mut image = Image::new(raster.width, raster.height, ColorSpace::Monochrome)
            .map_err(CodecError::libheif)?;
        image
            .create_plane(Channel::Y, raster.width, raster.height, 8)
            .map_err(CodecError::libheif)?;
        let plane = image
            .planes_mut()
            .y
            .ok_or_else(|| CodecError::invalid("libheif did not allocate the matte Y plane"))?;
        let width = raster.width as usize;
        let height = raster.height as usize;
        for (source, dest) in raster
            .data
            .chunks_exact(raster.bytes_per_row)
            .zip(plane.data.chunks_mut(plane.stride))
            .take(height)
        {
            dest[..width].copy_from_slice(&source[..width]);
        }

        let mut encoder = lib
            .encoder_for_format(CompressionFormat::Hevc)
            .map_err(CodecError::libheif)?;
        encoder
            .set_quality(EncoderQuality::LossLess)
            .map_err(CodecError::libheif)?;
        let mut context = HeifContext::new().map_err(CodecError::libheif)?;
        context
            .encode_image(&image, &mut encoder, None)
            .map_err(CodecError::libheif)?;
        let encoded = context.write_to_bytes().map_err(CodecError::libheif)?;
        validate_primary_container(&encoded, raster.width, raster.height)?;
        Ok(encoded)
    }

    /// Encode a complete RGB primary rendition as a standalone HEIC container.
    ///
    /// JPEG Motion Photo conversion needs this operation because, unlike ProXDR,
    /// its base rendition is JPEG and cannot be remuxed into HEIF byte-for-byte.
    /// Codec/container details stay in the provider; higher layers only exchange
    /// typed rasters and compressed HEIF bytes.
    pub fn encode_primary_heif(&self, request: &PrimaryHeifEncodeRequest) -> Result<Vec<u8>> {
        self.encode_oriented_primary_heif(request, Orientation::Normal)
    }

    /// Record a JPEG source's storage-to-display transform without rotating its
    /// compressed coordinate system, which can also be used by depth metadata.
    pub fn encode_oriented_primary_heif(
        &self,
        request: &PrimaryHeifEncodeRequest,
        orientation: Orientation,
    ) -> Result<Vec<u8>> {
        request.raster.validate()?;
        if request.raster.format != RasterPixelFormat::Rgb8 {
            return Err(CodecError::invalid(
                "primary HEIF encoding requires an RGB8 raster",
            ));
        }
        if request.quality > 100 {
            return Err(CodecError::invalid(
                "primary HEIF quality must be in the 0...100 range",
            ));
        }
        if let Some(exif) = request.exif_tiff.as_ref() {
            if !(exif.starts_with(b"II") || exif.starts_with(b"MM")) {
                return Err(CodecError::invalid(
                    "primary HEIF EXIF must begin at a TIFF II/MM header",
                ));
            }
        }

        let lib = checked_libheif()?;
        let mut image = Image::new(
            request.raster.width,
            request.raster.height,
            ColorSpace::Rgb(RgbChroma::C444),
        )
        .map_err(CodecError::libheif)?;
        for channel in [Channel::R, Channel::G, Channel::B] {
            image
                .create_plane(channel, request.raster.width, request.raster.height, 8)
                .map_err(CodecError::libheif)?;
        }
        let planes = image.planes_mut();
        let r = planes
            .r
            .ok_or_else(|| CodecError::invalid("libheif did not allocate primary R plane"))?;
        let g = planes
            .g
            .ok_or_else(|| CodecError::invalid("libheif did not allocate primary G plane"))?;
        let b = planes
            .b
            .ok_or_else(|| CodecError::invalid("libheif did not allocate primary B plane"))?;
        copy_primary_rgb_planes(
            r.data, r.stride, g.data, g.stride, b.data, b.stride, request,
        )?;

        let icc = request.icc_profile.as_deref().unwrap_or(SRGB_ICC);
        let profile = ColorProfileRaw::new(color_profile_types::PROF, icc.to_vec());
        image
            .set_color_profile_raw(&profile)
            .map_err(CodecError::libheif)?;

        let mut encoder = lib
            .encoder_for_format(CompressionFormat::Hevc)
            .map_err(CodecError::libheif)?;
        encoder
            .set_quality(EncoderQuality::Lossy(request.quality))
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

        let mut context = HeifContext::new().map_err(CodecError::libheif)?;
        let options = if orientation == Orientation::Normal {
            None
        } else {
            let native = match orientation {
                Orientation::Normal => ImageOrientation::Normal,
                Orientation::FlipHorizontal => ImageOrientation::FlipHorizontally,
                Orientation::Rotate180 => ImageOrientation::Rotate180,
                Orientation::FlipVertical => ImageOrientation::FlipVertically,
                Orientation::Transpose => ImageOrientation::Rotate90CwThenFlipHorizontally,
                Orientation::Rotate90Clockwise => ImageOrientation::Rotate90Cw,
                Orientation::Transverse => ImageOrientation::Rotate90CwThenFlipVertically,
                Orientation::Rotate90CounterClockwise => ImageOrientation::Rotate270Cw,
            };
            let mut options = EncodingOptions::new().map_err(CodecError::libheif)?;
            options.set_image_orientation(native);
            Some(options)
        };
        let handle = context
            .encode_image(&image, &mut encoder, options)
            .map_err(CodecError::libheif)?;
        if let Some(exif) = request.exif_tiff.as_ref() {
            // HEIF permits an Exif item to start directly at the TIFF header
            // (offset 0), but Android's ExifInterface expects the JPEG APP1
            // identifier before the TIFF data. libheif locates the TIFF header
            // and writes the resulting 6-byte offset into the Exif item.
            // This keeps the TIFF payload byte-for-byte intact while making
            // metadata accessible to Android gallery implementations.
            let mut exif_with_identifier = Vec::with_capacity(exif.len() + 6);
            exif_with_identifier.extend_from_slice(b"Exif\0\0");
            exif_with_identifier.extend_from_slice(exif);
            context
                .add_exif_metadata(&handle, &exif_with_identifier)
                .map_err(CodecError::libheif)?;
        }
        let encoded = context.write_to_bytes().map_err(CodecError::libheif)?;
        let (width, height) =
            orientation.output_dimensions(request.raster.width, request.raster.height);
        validate_primary_container(&encoded, width, height)?;
        Ok(encoded)
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_primary_rgb_planes(
    r: &mut [u8],
    r_stride: usize,
    g: &mut [u8],
    g_stride: usize,
    b: &mut [u8],
    b_stride: usize,
    request: &PrimaryHeifEncodeRequest,
) -> Result<()> {
    for y in 0..request.raster.height {
        let y =
            usize::try_from(y).map_err(|_| CodecError::invalid("primary HEIF y exceeds usize"))?;
        let source_row = y
            .checked_mul(request.raster.bytes_per_row)
            .ok_or_else(|| CodecError::invalid("primary source row offset overflows"))?;
        let r_row = y
            .checked_mul(r_stride)
            .ok_or_else(|| CodecError::invalid("primary R row offset overflows"))?;
        let g_row = y
            .checked_mul(g_stride)
            .ok_or_else(|| CodecError::invalid("primary G row offset overflows"))?;
        let b_row = y
            .checked_mul(b_stride)
            .ok_or_else(|| CodecError::invalid("primary B row offset overflows"))?;
        for x in 0..request.raster.width {
            let x = usize::try_from(x)
                .map_err(|_| CodecError::invalid("primary HEIF x exceeds usize"))?;
            let source = source_row
                .checked_add(
                    x.checked_mul(3)
                        .ok_or_else(|| CodecError::invalid("primary RGB offset overflows"))?,
                )
                .ok_or_else(|| CodecError::invalid("primary RGB offset overflows"))?;
            r[r_row + x] = request.raster.data[source];
            g[g_row + x] = request.raster.data[source + 1];
            b[b_row + x] = request.raster.data[source + 2];
        }
    }
    Ok(())
}

fn validate_primary_container(encoded: &[u8], width: u32, height: u32) -> Result<()> {
    let context = HeifContext::read_from_bytes(encoded).map_err(CodecError::libheif)?;
    let handle = context
        .primary_image_handle()
        .map_err(CodecError::libheif)?;
    if handle.width() != width || handle.height() != height {
        return Err(CodecError::invalid(format!(
            "primary HEIF dimensions changed during encode: expected {width}x{height}, got {}x{}",
            handle.width(),
            handle.height()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Raster8, RasterPixelFormat};

    fn raster() -> Raster8 {
        let width = 17_u32;
        let height = 13_u32;
        let row = usize::try_from(width).unwrap() * 3;
        let mut data = vec![0_u8; row * usize::try_from(height).unwrap()];
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        Raster8::new(width, height, row, RasterPixelFormat::Rgb8, data).unwrap()
    }

    #[test]
    fn encodes_primary_heif_that_libheif_can_decode() {
        let source = raster();
        let request = PrimaryHeifEncodeRequest::live_photo(source.clone(), None);
        let encoded = LibHeifProvider::new()
            .encode_primary_heif(&request)
            .unwrap();
        let context = HeifContext::read_from_bytes(&encoded).unwrap();
        let handle = context.primary_image_handle().unwrap();
        assert_eq!(handle.color_profile_raw().unwrap().data, SRGB_ICC);
        assert_eq!(
            (handle.width(), handle.height()),
            (source.width, source.height)
        );
        let lib = checked_libheif().unwrap();
        let decoded = lib
            .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgb), None)
            .unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (source.width, source.height)
        );
    }

    #[test]
    fn rejects_non_tiff_exif_before_calling_libheif() {
        let request = PrimaryHeifEncodeRequest::live_photo(raster(), None)
            .with_exif_tiff(b"Exif\0\0not-a-tiff".to_vec());
        let error = LibHeifProvider::new()
            .encode_primary_heif(&request)
            .expect_err("non-TIFF EXIF must fail before encode");
        assert!(error.to_string().contains("TIFF II/MM"));
    }

    #[test]
    fn encodes_exif_with_android_readable_identifier_without_changing_tiff() {
        // Empty TIFF IFD0: little-endian TIFF header, zero entries and no next IFD.
        let tiff = b"II*\0\x08\0\0\0\0\0\0\0\0\0";
        let request =
            PrimaryHeifEncodeRequest::live_photo(raster(), None).with_exif_tiff(tiff.to_vec());
        let encoded = LibHeifProvider::new()
            .encode_primary_heif(&request)
            .unwrap();
        let context = HeifContext::read_from_bytes(&encoded).unwrap();
        let handle = context.primary_image_handle().unwrap();
        let metadata = handle.all_metadata();
        assert_eq!(metadata.len(), 1);
        let mut expected = vec![0, 0, 0, 6];
        expected.extend_from_slice(b"Exif\0\0");
        expected.extend_from_slice(tiff);
        assert_eq!(metadata[0].raw_data, expected);
    }

    #[test]
    fn lossless_matte_preserves_all_samples_and_odd_geometry() {
        let (width, height, stride) = (65, 67, 72);
        let data: Vec<_> = (0..stride * height).map(|index| index as u8).collect();
        let expected: Vec<_> = data
            .chunks_exact(stride)
            .flat_map(|row| row[..width].iter().copied())
            .collect();
        let raster = Raster8::new(
            width as u32,
            height as u32,
            stride,
            RasterPixelFormat::Mono8,
            data,
        )
        .unwrap();
        let provider = LibHeifProvider::new();
        let encoded = provider.encode_lossless_matte_heif(&raster).unwrap();
        let context = HeifContext::read_from_bytes(&encoded).unwrap();
        let item_id = context.primary_image_handle().unwrap().item_id();
        let decoded = provider
            .decode_item_raster(&encoded, item_id, RasterPixelFormat::Mono8)
            .unwrap();
        assert_eq!(
            (decoded.width, decoded.height),
            (raster.width, raster.height)
        );
        assert_eq!(decoded.data, expected);
    }
}
