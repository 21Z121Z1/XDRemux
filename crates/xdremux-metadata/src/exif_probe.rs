//! Pure-Rust EXIF TIFF camera-fact reader for cross-platform Portrait and Styles
//! pipelines (zero Apple ImageIO or external EXIF tool dependency).

use crate::error::{MetadataError, Result};

/// Normalized or pixel-space EXIF `SubjectArea` (tag `0x9214`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExifSubjectArea {
    Point {
        x: u16,
        y: u16,
    },
    Circle {
        x: u16,
        y: u16,
        diameter: u16,
    },
    Rectangle {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
}

/// Camera and geometry facts read directly from raw TIFF EXIF bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExifCameraFacts {
    pub orientation: Option<u8>,
    pub focal_length_mm: Option<f64>,
    pub focal_length_35mm: Option<f64>,
    pub digital_zoom_ratio: Option<f64>,
    pub f_number: Option<f64>,
    pub lens_model: Option<String>,
    pub subject_area: Option<ExifSubjectArea>,
    pub pixel_x_dimension: Option<u32>,
    pub pixel_y_dimension: Option<u32>,
    pub has_apple_makernote: bool,
}

#[derive(Debug, Clone, Copy)]
enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    fn read_u16(self, data: &[u8], offset: usize) -> Option<u16> {
        let bytes = data.get(offset..offset + 2)?;
        Some(match self {
            Self::Little => u16::from_le_bytes([bytes[0], bytes[1]]),
            Self::Big => u16::from_be_bytes([bytes[0], bytes[1]]),
        })
    }

    fn read_u32(self, data: &[u8], offset: usize) -> Option<u32> {
        let bytes = data.get(offset..offset + 4)?;
        Some(match self {
            Self::Little => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            Self::Big => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        })
    }

    fn read_i32(self, data: &[u8], offset: usize) -> Option<i32> {
        self.read_u32(data, offset).map(|v| v as i32)
    }
}

const TIFF_ORIENTATION: u16 = 0x0112;
const TIFF_EXIF_IFD_POINTER: u16 = 0x8769;
const EXIF_FNUMBER: u16 = 0x829D;
const EXIF_FOCAL_LENGTH: u16 = 0x920A;
const EXIF_SUBJECT_AREA: u16 = 0x9214;
const EXIF_MAKER_NOTE: u16 = 0x927C;
const EXIF_PIXEL_X_DIM: u16 = 0xA002;
const EXIF_PIXEL_Y_DIM: u16 = 0xA003;
const EXIF_DIGITAL_ZOOM_RATIO: u16 = 0xA404;
const EXIF_FOCAL_LENGTH_35MM: u16 = 0xA405;
const EXIF_LENS_MODEL: u16 = 0xA434;

const TIFF_ASCII: u16 = 2;
const TIFF_SHORT: u16 = 3;
const TIFF_LONG: u16 = 4;
const TIFF_RATIONAL: u16 = 5;
const TIFF_UNDEFINED: u16 = 7;
const TIFF_SRATIONAL: u16 = 10;

fn tiff_type_size(field_type: u16) -> Option<usize> {
    match field_type {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

fn entry_value_slice(
    tiff: &[u8],
    order: ByteOrder,
    entry_offset: usize,
    field_type: u16,
    count: u32,
) -> Option<&[u8]> {
    let elem_size = tiff_type_size(field_type)?;
    let byte_len = usize::try_from(count).ok()?.checked_mul(elem_size)?;
    if byte_len <= 4 {
        tiff.get(entry_offset + 8..entry_offset + 8 + byte_len)
    } else {
        let offset = usize::try_from(order.read_u32(tiff, entry_offset + 8)?).ok()?;
        let end = offset.checked_add(byte_len)?;
        tiff.get(offset..end)
    }
}

fn read_uint_scalar(slice: &[u8], order: ByteOrder, field_type: u16) -> Option<u32> {
    match field_type {
        TIFF_SHORT => order.read_u16(slice, 0).map(u32::from),
        TIFF_LONG => order.read_u32(slice, 0),
        _ => None,
    }
}

fn read_rational_f64(slice: &[u8], order: ByteOrder, field_type: u16) -> Option<f64> {
    match field_type {
        TIFF_RATIONAL => {
            let num = order.read_u32(slice, 0)?;
            let den = order.read_u32(slice, 4)?;
            (den != 0).then(|| f64::from(num) / f64::from(den))
        }
        TIFF_SRATIONAL => {
            let num = order.read_i32(slice, 0)?;
            let den = order.read_i32(slice, 4)?;
            (den != 0).then(|| f64::from(num) / f64::from(den))
        }
        TIFF_SHORT | TIFF_LONG => read_uint_scalar(slice, order, field_type).map(f64::from),
        _ => None,
    }
}

fn read_ascii_trimmed(slice: &[u8]) -> Option<String> {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let text = std::str::from_utf8(&slice[..end]).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn parse_subject_area(
    slice: &[u8],
    order: ByteOrder,
    field_type: u16,
    count: u32,
) -> Option<ExifSubjectArea> {
    if field_type != TIFF_SHORT {
        return None;
    }
    match count {
        2 => Some(ExifSubjectArea::Point {
            x: order.read_u16(slice, 0)?,
            y: order.read_u16(slice, 2)?,
        }),
        3 => Some(ExifSubjectArea::Circle {
            x: order.read_u16(slice, 0)?,
            y: order.read_u16(slice, 2)?,
            diameter: order.read_u16(slice, 4)?,
        }),
        4 => Some(ExifSubjectArea::Rectangle {
            x: order.read_u16(slice, 0)?,
            y: order.read_u16(slice, 2)?,
            width: order.read_u16(slice, 4)?,
            height: order.read_u16(slice, 6)?,
        }),
        _ => None,
    }
}

/// Probe camera calibration, focus subject area, and orientation fields from a
/// raw TIFF EXIF payload (starting with `II\x2a\x00` or `MM\x00\x2a`, or
/// prefixed with `Exif\0\0`).
pub fn probe_exif_camera_facts(raw: &[u8]) -> Result<ExifCameraFacts> {
    let tiff = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
    if tiff.len() < 8 {
        return Err(MetadataError::invalid(
            "EXIF probe",
            "EXIF TIFF header is truncated",
        ));
    }
    let order = match &tiff[0..2] {
        b"II" => ByteOrder::Little,
        b"MM" => ByteOrder::Big,
        _ => {
            return Err(MetadataError::invalid(
                "EXIF probe",
                "EXIF TIFF byte order is invalid",
            ))
        }
    };
    if order.read_u16(tiff, 2) != Some(42) {
        return Err(MetadataError::invalid(
            "EXIF probe",
            "EXIF TIFF magic number is not 42",
        ));
    }
    let ifd0_offset = usize::try_from(
        order
            .read_u32(tiff, 4)
            .ok_or_else(|| MetadataError::invalid("EXIF probe", "EXIF IFD0 offset is missing"))?,
    )
    .map_err(|_| MetadataError::invalid("EXIF probe", "EXIF IFD0 offset overflows usize"))?;

    let mut facts = ExifCameraFacts::default();
    let mut exif_ifd_offset = None;

    if let Some(count) = order.read_u16(tiff, ifd0_offset) {
        for index in 0..usize::from(count) {
            let entry_offset = match ifd0_offset
                .checked_add(2)
                .and_then(|base| base.checked_add(index * 12))
            {
                Some(offset) if offset + 12 <= tiff.len() => offset,
                _ => break,
            };
            let Some(tag) = order.read_u16(tiff, entry_offset) else {
                break;
            };
            let Some(field_type) = order.read_u16(tiff, entry_offset + 2) else {
                break;
            };
            let Some(item_count) = order.read_u32(tiff, entry_offset + 4) else {
                break;
            };
            let Some(slice) = entry_value_slice(tiff, order, entry_offset, field_type, item_count)
            else {
                continue;
            };
            match tag {
                TIFF_ORIENTATION => {
                    if let Some(v) = read_uint_scalar(slice, order, field_type) {
                        if (1..=8).contains(&v) {
                            facts.orientation = Some(v as u8);
                        }
                    }
                }
                TIFF_EXIF_IFD_POINTER => {
                    if let Some(ptr) = read_uint_scalar(slice, order, field_type) {
                        exif_ifd_offset = usize::try_from(ptr).ok();
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(sub_offset) = exif_ifd_offset {
        if let Some(count) = order.read_u16(tiff, sub_offset) {
            for index in 0..usize::from(count) {
                let entry_offset = match sub_offset
                    .checked_add(2)
                    .and_then(|base| base.checked_add(index * 12))
                {
                    Some(offset) if offset + 12 <= tiff.len() => offset,
                    _ => break,
                };
                let Some(tag) = order.read_u16(tiff, entry_offset) else {
                    break;
                };
                let Some(field_type) = order.read_u16(tiff, entry_offset + 2) else {
                    break;
                };
                let Some(item_count) = order.read_u32(tiff, entry_offset + 4) else {
                    break;
                };
                let Some(slice) =
                    entry_value_slice(tiff, order, entry_offset, field_type, item_count)
                else {
                    continue;
                };
                match tag {
                    EXIF_FNUMBER => {
                        facts.f_number = read_rational_f64(slice, order, field_type)
                            .filter(|v| v.is_finite() && *v > 0.0);
                    }
                    EXIF_FOCAL_LENGTH => {
                        facts.focal_length_mm = read_rational_f64(slice, order, field_type)
                            .filter(|v| v.is_finite() && *v > 0.0);
                    }
                    EXIF_FOCAL_LENGTH_35MM => {
                        facts.focal_length_35mm = read_rational_f64(slice, order, field_type)
                            .filter(|v| v.is_finite() && *v > 0.0);
                    }
                    EXIF_DIGITAL_ZOOM_RATIO => {
                        facts.digital_zoom_ratio = read_rational_f64(slice, order, field_type)
                            .filter(|v| v.is_finite() && *v > 0.0);
                    }
                    EXIF_LENS_MODEL if field_type == TIFF_ASCII => {
                        facts.lens_model = read_ascii_trimmed(slice);
                    }
                    EXIF_SUBJECT_AREA => {
                        facts.subject_area =
                            parse_subject_area(slice, order, field_type, item_count);
                    }
                    EXIF_PIXEL_X_DIM => {
                        facts.pixel_x_dimension = read_uint_scalar(slice, order, field_type);
                    }
                    EXIF_PIXEL_Y_DIM => {
                        facts.pixel_y_dimension = read_uint_scalar(slice, order, field_type);
                    }
                    EXIF_MAKER_NOTE if matches!(field_type, TIFF_UNDEFINED | 1) => {
                        facts.has_apple_makernote = slice.starts_with(b"Apple iOS\0\0\x01");
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_exif_tiff() -> Vec<u8> {
        let mut out = Vec::new();
        // Little-endian TIFF header -> IFD0 at offset 8
        out.extend_from_slice(b"II");
        out.extend_from_slice(&42_u16.to_le_bytes());
        out.extend_from_slice(&8_u32.to_le_bytes());

        // IFD0: 2 entries (Orientation = 6, ExifIFD pointer)
        let exif_ifd_offset = 8 + 2 + 2 * 12 + 4; // 38
        out.extend_from_slice(&2_u16.to_le_bytes());
        // Orientation (0x0112), SHORT(3), count 1, value 6
        out.extend_from_slice(&TIFF_ORIENTATION.to_le_bytes());
        out.extend_from_slice(&TIFF_SHORT.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&6_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        // ExifIFD pointer (0x8769), LONG(4), count 1, value exif_ifd_offset
        out.extend_from_slice(&TIFF_EXIF_IFD_POINTER.to_le_bytes());
        out.extend_from_slice(&TIFF_LONG.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&(exif_ifd_offset as u32).to_le_bytes());
        // Next IFD = 0
        out.extend_from_slice(&0_u32.to_le_bytes());
        assert_eq!(out.len(), exif_ifd_offset);

        // ExifIFD: 6 entries
        let mut extra = Vec::new();
        let extra_base = exif_ifd_offset + 2 + 6 * 12 + 4;
        let mut push_extra = |bytes: &[u8]| -> u32 {
            let offset = (extra_base + extra.len()) as u32;
            extra.extend_from_slice(bytes);
            offset
        };

        let fnum_off = push_extra(&[18_u32.to_le_bytes(), 10_u32.to_le_bytes()].concat());
        let focal_off = push_extra(&[68_u32.to_le_bytes(), 10_u32.to_le_bytes()].concat());
        let subj_off = push_extra(
            &[
                1000_u16.to_le_bytes(),
                1500_u16.to_le_bytes(),
                400_u16.to_le_bytes(),
                400_u16.to_le_bytes(),
            ]
            .concat(),
        );
        let zoom_off = push_extra(&[200_u32.to_le_bytes(), 100_u32.to_le_bytes()].concat());
        let lens = b"OPPO back camera 24mm f/1.8\0";
        let lens_off = push_extra(lens);

        out.extend_from_slice(&6_u16.to_le_bytes());
        // FNumber
        out.extend_from_slice(&EXIF_FNUMBER.to_le_bytes());
        out.extend_from_slice(&TIFF_RATIONAL.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&fnum_off.to_le_bytes());
        // FocalLength
        out.extend_from_slice(&EXIF_FOCAL_LENGTH.to_le_bytes());
        out.extend_from_slice(&TIFF_RATIONAL.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&focal_off.to_le_bytes());
        // SubjectArea
        out.extend_from_slice(&EXIF_SUBJECT_AREA.to_le_bytes());
        out.extend_from_slice(&TIFF_SHORT.to_le_bytes());
        out.extend_from_slice(&4_u32.to_le_bytes());
        out.extend_from_slice(&subj_off.to_le_bytes());
        // DigitalZoomRatio
        out.extend_from_slice(&EXIF_DIGITAL_ZOOM_RATIO.to_le_bytes());
        out.extend_from_slice(&TIFF_RATIONAL.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&zoom_off.to_le_bytes());
        // FocalLengthIn35mmFilm = 48
        out.extend_from_slice(&EXIF_FOCAL_LENGTH_35MM.to_le_bytes());
        out.extend_from_slice(&TIFF_SHORT.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&48_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        // LensModel
        out.extend_from_slice(&EXIF_LENS_MODEL.to_le_bytes());
        out.extend_from_slice(&TIFF_ASCII.to_le_bytes());
        out.extend_from_slice(&(lens.len() as u32).to_le_bytes());
        out.extend_from_slice(&lens_off.to_le_bytes());

        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&extra);
        out
    }

    #[test]
    fn exif_probe_extracts_camera_calibration_orientation_and_subject_area() {
        let tiff = build_synthetic_exif_tiff();
        let facts = probe_exif_camera_facts(&tiff).unwrap();
        assert_eq!(facts.orientation, Some(6));
        assert!((facts.f_number.unwrap() - 1.8).abs() < 1e-9);
        assert!((facts.focal_length_mm.unwrap() - 6.8).abs() < 1e-9);
        assert_eq!(facts.focal_length_35mm, Some(48.0));
        assert_eq!(facts.digital_zoom_ratio, Some(2.0));
        assert_eq!(
            facts.lens_model.as_deref(),
            Some("OPPO back camera 24mm f/1.8")
        );
        assert_eq!(
            facts.subject_area,
            Some(ExifSubjectArea::Rectangle {
                x: 1000,
                y: 1500,
                width: 400,
                height: 400
            })
        );
        assert!(!facts.has_apple_makernote);
        assert!(probe_exif_camera_facts(b"not-a-tiff").is_err());
    }
}
