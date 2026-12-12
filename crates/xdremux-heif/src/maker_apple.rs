//! Pure-Rust Apple MakerNote reader and writer for Photographic Styles tag 84
//! (`0x0054`) and Texture/Styles `ImageProcessingFlags` tag 25 (`0x0019`).
//!
//! Preserves all existing source EXIF fields and any existing Apple MakerNote
//! tags (such as Apple HDR Gain Map rationals). Never fabricates camera models,
//! lenses, capture timestamps, or capture UUIDs.

use std::collections::BTreeMap;

use xdremux_format::exif::read_item_payload;
use xdremux_format::isobmff::{
    make_box, make_full_box, make_iinf_box, make_iloc_box, make_iref_box, parse_boxes,
    parse_meta_box, scan_top_level_boxes, IlocEntry, IlocExtent, IrefEntry, EXIF, FTYP, IDAT, IINF,
    ILOC, INFE, IREF, MDAT, META,
};
use xdremux_format::Endian;

use crate::error::{HeifError, Result};

pub const APPLE_MAKERNOTE_PREFIX: &[u8] = b"Apple iOS\0\0\x01";
pub const APPLE_IMAGE_PROCESSING_FLAGS_TAG: u16 = 0x0019;
pub const APPLE_SMART_STYLE_EDIT_STATE_TAG: u16 = 0x0054;
pub const STYLES_IMAGE_PROCESSING_FLAG: u32 = 0x0020_0000;
pub const TEXTURE_IMAGE_PROCESSING_FLAG: u32 = 0x0000_2000;
pub const TEXTURE_IMAGE_PROCESSING_FLAGS: u32 =
    STYLES_IMAGE_PROCESSING_FLAG | TEXTURE_IMAGE_PROCESSING_FLAG;

const TIFF_TYPE_LONG: u16 = 4;
const TIFF_TYPE_UNDEFINED: u16 = 7;
const TIFF_TYPE_SIGNED_LONG: u16 = 9;

fn invalid(message: impl Into<String>) -> HeifError {
    HeifError::invalid(message)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MakerAppleStylesState {
    /// Decoded key->integer map stored in Apple MakerNote tag 84 (`0x0054`).
    pub tag84_smart_style: Option<BTreeMap<String, i64>>,
    /// Raw 32-bit `ImageProcessingFlags` stored in Apple MakerNote tag 25 (`0x0019`).
    pub image_processing_flags: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MakerNoteEntry {
    pub field_type: u16,
    pub item_count: u32,
    pub value_offset: usize,
    pub value_length: usize,
}

pub(crate) fn read_u16_at(bytes: &[u8], offset: usize, endian: Endian) -> Result<u16> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| invalid("Apple MakerNote u16 is outside payload"))?;
    Ok(match endian {
        Endian::Big => u16::from_be_bytes([value[0], value[1]]),
        Endian::Little => u16::from_le_bytes([value[0], value[1]]),
    })
}

pub(crate) fn read_u32_at(bytes: &[u8], offset: usize, endian: Endian) -> Result<u32> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid("Apple MakerNote u32 is outside payload"))?;
    Ok(match endian {
        Endian::Big => u32::from_be_bytes([value[0], value[1], value[2], value[3]]),
        Endian::Little => u32::from_le_bytes([value[0], value[1], value[2], value[3]]),
    })
}

pub(crate) fn write_u16_at(
    bytes: &mut [u8],
    offset: usize,
    value: u16,
    endian: Endian,
) -> Result<()> {
    let destination = bytes
        .get_mut(offset..offset + 2)
        .ok_or_else(|| invalid("Apple MakerNote u16 patch is outside payload"))?;
    match endian {
        Endian::Big => destination.copy_from_slice(&value.to_be_bytes()),
        Endian::Little => destination.copy_from_slice(&value.to_le_bytes()),
    }
    Ok(())
}

pub(crate) fn write_u32_at(
    bytes: &mut [u8],
    offset: usize,
    value: u32,
    endian: Endian,
) -> Result<()> {
    let destination = bytes
        .get_mut(offset..offset + 4)
        .ok_or_else(|| invalid("Apple MakerNote u32 patch is outside payload"))?;
    match endian {
        Endian::Big => destination.copy_from_slice(&value.to_be_bytes()),
        Endian::Little => destination.copy_from_slice(&value.to_le_bytes()),
    }
    Ok(())
}

pub(crate) fn maker_note_byte_order(note: &[u8]) -> Result<Endian> {
    if !note.starts_with(APPLE_MAKERNOTE_PREFIX) || note.len() < 20 {
        return Err(invalid("source has no Apple MakerNote"));
    }
    match note.get(12..14) {
        Some(b"MM") => Ok(Endian::Big),
        Some(b"II") => Ok(Endian::Little),
        _ => Err(invalid("Apple MakerNote has no byte order")),
    }
}

fn tiff_type_size(field_type: u16) -> Option<usize> {
    match field_type {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

pub(crate) fn maker_note_entry(note: &[u8], wanted_tag: u16) -> Result<Option<MakerNoteEntry>> {
    let endian = maker_note_byte_order(note)?;
    let count = usize::from(read_u16_at(note, 14, endian)?);
    let table_end = 16usize
        .checked_add(
            count
                .checked_mul(12)
                .ok_or_else(|| invalid("Apple MakerNote entry table overflows"))?,
        )
        .ok_or_else(|| invalid("Apple MakerNote entry table overflows"))?;
    let next_ifd_end = table_end
        .checked_add(4)
        .ok_or_else(|| invalid("Apple MakerNote next-IFD pointer overflows"))?;
    if next_ifd_end > note.len() {
        return Err(invalid("Apple MakerNote entry table is truncated"));
    }

    let mut found = None;
    for index in 0..count {
        let entry_offset = 16 + index * 12;
        let entry = note
            .get(entry_offset..entry_offset + 12)
            .ok_or_else(|| invalid("Apple MakerNote entry is truncated"))?;
        if read_u16_at(entry, 0, endian)? != wanted_tag {
            continue;
        }
        if found.is_some() {
            return Err(invalid(format!(
                "Apple MakerNote contains duplicate tag {wanted_tag}"
            )));
        }
        let field_type = read_u16_at(entry, 2, endian)?;
        let item_count = read_u32_at(entry, 4, endian)?;
        let element_size = tiff_type_size(field_type).ok_or_else(|| {
            invalid(format!(
                "Apple MakerNote tag {wanted_tag} uses unknown TIFF type {field_type}"
            ))
        })?;
        let value_length = usize::try_from(item_count)
            .ok()
            .and_then(|value| value.checked_mul(element_size))
            .ok_or_else(|| invalid("Apple MakerNote value length overflows"))?;
        let value_offset = if value_length <= 4 {
            entry_offset + 8
        } else {
            usize::try_from(read_u32_at(entry, 8, endian)?)
                .map_err(|_| invalid("Apple MakerNote value offset exceeds usize"))?
        };
        let value_end = value_offset
            .checked_add(value_length)
            .ok_or_else(|| invalid("Apple MakerNote value range overflows"))?;
        if value_end > note.len() {
            return Err(invalid(format!(
                "Apple MakerNote tag {wanted_tag} value is outside payload"
            )));
        }
        found = Some(MakerNoteEntry {
            field_type,
            item_count,
            value_offset,
            value_length,
        });
    }
    Ok(found)
}

/// Serialize a flat ASCII-keyed integer dictionary into a standard Apple
/// `bplist00` binary property list (matching MakerNote tag 84 / `0x0054`).
pub fn serialize_bplist_int_dict(entries: &BTreeMap<String, i64>) -> Result<Vec<u8>> {
    if entries.len() > 128 {
        return Err(invalid("MakerNote bplist dictionary exceeds 128 entries"));
    }
    for key in entries.keys() {
        if !key.is_ascii() || key.len() > 255 {
            return Err(invalid("MakerNote bplist key must be short ASCII"));
        }
    }

    // Object 0 = root dict; objects 1..=N = keys; objects N+1..=2N = ints.
    let n = entries.len();
    let num_objects = 1 + 2 * n;
    let obj_ref_size: u8 = if num_objects <= 255 { 1 } else { 2 };

    let mut out = b"bplist00".to_vec();
    let mut offsets = Vec::with_capacity(num_objects);

    // Object 0: dictionary header + key refs + value refs.
    offsets.push(out.len());
    if n < 15 {
        out.push(0xD0 | (n as u8));
    } else {
        out.push(0xDF);
        out.push(0x10);
        out.push(n as u8);
    }
    for i in 0..n {
        let key_ref = 1 + i;
        if obj_ref_size == 1 {
            out.push(key_ref as u8);
        } else {
            out.extend_from_slice(&(key_ref as u16).to_be_bytes());
        }
    }
    for i in 0..n {
        let val_ref = 1 + n + i;
        if obj_ref_size == 1 {
            out.push(val_ref as u8);
        } else {
            out.extend_from_slice(&(val_ref as u16).to_be_bytes());
        }
    }

    // Key objects (ASCII strings)
    for key in entries.keys() {
        offsets.push(out.len());
        let bytes = key.as_bytes();
        if bytes.len() < 15 {
            out.push(0x50 | (bytes.len() as u8));
        } else {
            out.push(0x5F);
            out.push(0x10);
            out.push(bytes.len() as u8);
        }
        out.extend_from_slice(bytes);
    }

    // Integer value objects
    for &value in entries.values() {
        offsets.push(out.len());
        if (0..=0xFF).contains(&value) {
            out.push(0x10);
            out.push(value as u8);
        } else if (0..=0xFFFF).contains(&value) {
            out.push(0x11);
            out.extend_from_slice(&(value as u16).to_be_bytes());
        } else if (0..=0xFFFF_FFFF).contains(&value) {
            out.push(0x12);
            out.extend_from_slice(&(value as u32).to_be_bytes());
        } else {
            // bplist00 stores signed negative or 64-bit ints as 8-byte big-endian (0x13).
            out.push(0x13);
            out.extend_from_slice(&value.to_be_bytes());
        }
    }

    let offset_table_offset = out.len() as u64;
    let offset_int_size: u8 = if offset_table_offset <= 0xFF {
        1
    } else if offset_table_offset <= 0xFFFF {
        2
    } else {
        4
    };
    for offset in offsets {
        match offset_int_size {
            1 => out.push(offset as u8),
            2 => out.extend_from_slice(&(offset as u16).to_be_bytes()),
            _ => out.extend_from_slice(&(offset as u32).to_be_bytes()),
        }
    }

    // 32-byte bplist00 trailer
    out.extend_from_slice(&[0_u8; 6]);
    out.push(offset_int_size);
    out.push(obj_ref_size);
    out.extend_from_slice(&(num_objects as u64).to_be_bytes());
    out.extend_from_slice(&0_u64.to_be_bytes()); // top_object = 0
    out.extend_from_slice(&offset_table_offset.to_be_bytes());
    Ok(out)
}

fn read_be_uint(bytes: &[u8]) -> Result<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return Err(invalid("invalid bplist integer width"));
    }
    let mut val = 0_u64;
    for &b in bytes {
        val = (val << 8) | u64::from(b);
    }
    Ok(val)
}

fn parse_bplist_length(data: &[u8], pos: usize, low_nibble: u8) -> Result<(usize, usize)> {
    if low_nibble != 0x0F {
        return Ok((usize::from(low_nibble), pos));
    }
    let marker = *data
        .get(pos)
        .ok_or_else(|| invalid("truncated bplist extended length"))?;
    if marker >> 4 != 0x1 {
        return Err(invalid("bplist extended length is not an integer"));
    }
    let width = 1_usize << (marker & 0x0F);
    let len_bytes = data
        .get(pos + 1..pos + 1 + width)
        .ok_or_else(|| invalid("truncated bplist extended length value"))?;
    let count = usize::try_from(read_be_uint(len_bytes)?)
        .map_err(|_| invalid("bplist length overflows usize"))?;
    Ok((count, pos + 1 + width))
}

/// Deserialize a flat ASCII-keyed integer dictionary from a `bplist00` payload.
pub fn parse_bplist_int_dict(data: &[u8]) -> Result<BTreeMap<String, i64>> {
    if data.len() < 40 || !data.starts_with(b"bplist00") {
        return Err(invalid("MakerNote tag 84 payload is not a valid bplist00"));
    }
    let trailer = &data[data.len() - 32..];
    let offset_int_size = usize::from(trailer[6]);
    let obj_ref_size = usize::from(trailer[7]);
    let num_objects = usize::try_from(read_be_uint(&trailer[8..16])?)
        .map_err(|_| invalid("bplist object count overflows"))?;
    let top_object = usize::try_from(read_be_uint(&trailer[16..24])?)
        .map_err(|_| invalid("bplist top object overflows"))?;
    let offset_table_offset = usize::try_from(read_be_uint(&trailer[24..32])?)
        .map_err(|_| invalid("bplist offset table overflows"))?;

    if !matches!(offset_int_size, 1 | 2 | 4 | 8)
        || !matches!(obj_ref_size, 1 | 2 | 4 | 8)
        || top_object >= num_objects
    {
        return Err(invalid("bplist trailer fields are invalid"));
    }
    let offset_table_len = num_objects
        .checked_mul(offset_int_size)
        .ok_or_else(|| invalid("bplist offset table length overflows"))?;
    let offset_table_end = offset_table_offset
        .checked_add(offset_table_len)
        .ok_or_else(|| invalid("bplist offset table range overflows"))?;
    if offset_table_end > data.len() - 32 {
        return Err(invalid("bplist offset table extends into trailer"));
    }

    let mut offsets = Vec::with_capacity(num_objects);
    for i in 0..num_objects {
        let start = offset_table_offset + i * offset_int_size;
        let off = usize::try_from(read_be_uint(&data[start..start + offset_int_size])?)
            .map_err(|_| invalid("bplist object offset overflows"))?;
        if off >= offset_table_offset {
            return Err(invalid("bplist object offset points outside object region"));
        }
        offsets.push(off);
    }

    let read_string = |obj_idx: usize| -> Result<String> {
        let off = *offsets
            .get(obj_idx)
            .ok_or_else(|| invalid("bplist key ref out of bounds"))?;
        let marker = data[off];
        let kind = marker >> 4;
        let (len, body) = parse_bplist_length(data, off + 1, marker & 0x0F)?;
        match kind {
            0x5 => {
                let raw = data
                    .get(body..body + len)
                    .ok_or_else(|| invalid("bplist ASCII string truncated"))?;
                String::from_utf8(raw.to_vec())
                    .map_err(|_| invalid("bplist ASCII string is not valid UTF-8"))
            }
            0x6 => {
                let raw = data
                    .get(body..body + len * 2)
                    .ok_or_else(|| invalid("bplist UTF-16 string truncated"))?;
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16(&units).map_err(|_| invalid("bplist UTF-16 string is invalid"))
            }
            _ => Err(invalid("bplist dictionary key is not a string")),
        }
    };

    let read_int = |obj_idx: usize| -> Result<i64> {
        let off = *offsets
            .get(obj_idx)
            .ok_or_else(|| invalid("bplist value ref out of bounds"))?;
        let marker = data[off];
        if marker >> 4 != 0x1 {
            return Err(invalid("bplist dictionary value is not an integer"));
        }
        let width = 1_usize << (marker & 0x0F);
        let raw = data
            .get(off + 1..off + 1 + width)
            .ok_or_else(|| invalid("bplist integer truncated"))?;
        if width == 8 {
            Ok(i64::from_be_bytes(
                raw.try_into().map_err(|_| invalid("bad i64"))?,
            ))
        } else {
            Ok(read_be_uint(raw)? as i64)
        }
    };

    let root_off = offsets[top_object];
    let root_marker = data[root_off];
    if root_marker >> 4 != 0xD {
        return Err(invalid("bplist root object is not a dictionary"));
    }
    let (count, body) = parse_bplist_length(data, root_off + 1, root_marker & 0x0F)?;
    let refs_len = count
        .checked_mul(2)
        .and_then(|v| v.checked_mul(obj_ref_size))
        .ok_or_else(|| invalid("bplist dict ref table overflows"))?;
    if body + refs_len > offset_table_offset {
        return Err(invalid("bplist dict ref table truncated"));
    }

    let mut map = BTreeMap::new();
    for i in 0..count {
        let k_pos = body + i * obj_ref_size;
        let v_pos = body + (count + i) * obj_ref_size;
        let k_ref = usize::try_from(read_be_uint(&data[k_pos..k_pos + obj_ref_size])?)
            .map_err(|_| invalid("bplist key ref overflows"))?;
        let v_ref = usize::try_from(read_be_uint(&data[v_pos..v_pos + obj_ref_size])?)
            .map_err(|_| invalid("bplist val ref overflows"))?;
        map.insert(read_string(k_ref)?, read_int(v_ref)?);
    }
    Ok(map)
}

/// Upsert Apple MakerNote tags (`0x0054` bplist dict and/or OR bits into `0x0019`)
/// on an existing Apple MakerNote, or build a minimal Apple MakerNote when none
/// is present. Preserves every existing unknown tag untouched.
pub fn upsert_apple_makernote_tags(
    existing_note: Option<&[u8]>,
    tag84_dict: Option<&BTreeMap<String, i64>>,
    or_image_processing_flags: Option<u32>,
) -> Result<Vec<u8>> {
    let mut records: BTreeMap<u16, (u16, u32, Vec<u8>)> = BTreeMap::new();
    let endian = if let Some(note) = existing_note.filter(|n| n.starts_with(APPLE_MAKERNOTE_PREFIX))
    {
        let endian = maker_note_byte_order(note)?;
        let count = usize::from(read_u16_at(note, 14, endian)?);
        let table_end = 16usize
            .checked_add(
                count
                    .checked_mul(12)
                    .ok_or_else(|| invalid("Apple MakerNote entry table overflows"))?,
            )
            .ok_or_else(|| invalid("Apple MakerNote entry table overflows"))?;
        let next_ifd_end = table_end
            .checked_add(4)
            .ok_or_else(|| invalid("Apple MakerNote next-IFD pointer overflows"))?;
        if next_ifd_end > note.len() {
            return Err(invalid("Apple MakerNote entry table is truncated"));
        }
        let next_ifd = read_u32_at(note, table_end, endian)?;
        if next_ifd != 0 {
            return Err(invalid(
                "Apple MakerNote has a next IFD; refusing to rebuild unknown sub-IFD state",
            ));
        }

        for index in 0..count {
            let entry_offset = 16 + index * 12;
            let raw = note
                .get(entry_offset..entry_offset + 12)
                .ok_or_else(|| invalid("Apple MakerNote entry is truncated"))?;
            let tag = read_u16_at(raw, 0, endian)?;
            if records.contains_key(&tag) {
                return Err(invalid(format!(
                    "Apple MakerNote contains duplicate tag {tag}"
                )));
            }
            let field_type = read_u16_at(raw, 2, endian)?;
            let item_count = read_u32_at(raw, 4, endian)?;
            let element_size = tiff_type_size(field_type).ok_or_else(|| {
                invalid(format!(
                    "Apple MakerNote tag {tag} uses unsupported TIFF type {field_type}"
                ))
            })?;
            let value_length = usize::try_from(item_count)
                .ok()
                .and_then(|v| v.checked_mul(element_size))
                .ok_or_else(|| invalid("Apple MakerNote value length overflows"))?;
            let value = if value_length <= 4 {
                raw[8..8 + value_length].to_vec()
            } else {
                let offset = usize::try_from(read_u32_at(raw, 8, endian)?)
                    .map_err(|_| invalid("Apple MakerNote value offset exceeds usize"))?;
                let end = offset
                    .checked_add(value_length)
                    .ok_or_else(|| invalid("Apple MakerNote value range overflows"))?;
                note.get(offset..end)
                    .ok_or_else(|| invalid("Apple MakerNote tag value is outside payload"))?
                    .to_vec()
            };
            records.insert(tag, (field_type, item_count, value));
        }
        endian
    } else {
        Endian::Big
    };

    if let Some(flags) = or_image_processing_flags {
        let merged = if let Some((field_type, item_count, existing_bytes)) =
            records.get(&APPLE_IMAGE_PROCESSING_FLAGS_TAG)
        {
            if !matches!(*field_type, TIFF_TYPE_LONG | TIFF_TYPE_SIGNED_LONG)
                || *item_count != 1
                || existing_bytes.len() != 4
            {
                return Err(invalid(
                    "Apple MakerNote ImageProcessingFlags tag25 is not one 32-bit value",
                ));
            }
            read_u32_at(existing_bytes, 0, endian)? | flags
        } else {
            flags
        };
        let encoded = match endian {
            Endian::Big => merged.to_be_bytes().to_vec(),
            Endian::Little => merged.to_le_bytes().to_vec(),
        };
        records.insert(
            APPLE_IMAGE_PROCESSING_FLAGS_TAG,
            (TIFF_TYPE_SIGNED_LONG, 1, encoded),
        );
    }

    if let Some(dict) = tag84_dict {
        let bplist = serialize_bplist_int_dict(dict)?;
        let count = u32::try_from(bplist.len())
            .map_err(|_| invalid("MakerNote tag 84 bplist length exceeds u32"))?;
        records.insert(
            APPLE_SMART_STYLE_EDIT_STATE_TAG,
            (TIFF_TYPE_UNDEFINED, count, bplist),
        );
    }

    let new_count = u16::try_from(records.len())
        .map_err(|_| invalid("Apple MakerNote entry count exceeds u16"))?;
    let values_start = 16usize
        .checked_add(usize::from(new_count) * 12)
        .and_then(|v| v.checked_add(4))
        .ok_or_else(|| invalid("Apple MakerNote rebuilt offset overflows"))?;

    let mut output = Vec::with_capacity(values_start + 256);
    output.extend_from_slice(APPLE_MAKERNOTE_PREFIX);
    output.extend_from_slice(match endian {
        Endian::Big => b"MM",
        Endian::Little => b"II",
    });
    match endian {
        Endian::Big => output.extend_from_slice(&new_count.to_be_bytes()),
        Endian::Little => output.extend_from_slice(&new_count.to_le_bytes()),
    }

    let mut value_payload = Vec::new();
    for (tag, (field_type, item_count, value)) in records {
        let mut entry = [0_u8; 12];
        write_u16_at(&mut entry, 0, tag, endian)?;
        write_u16_at(&mut entry, 2, field_type, endian)?;
        write_u32_at(&mut entry, 4, item_count, endian)?;
        if value.len() <= 4 {
            entry[8..8 + value.len()].copy_from_slice(&value);
        } else {
            let value_offset = values_start
                .checked_add(value_payload.len())
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| invalid("Apple MakerNote rebuilt value offset overflows"))?;
            write_u32_at(&mut entry, 8, value_offset, endian)?;
            value_payload.extend_from_slice(&value);
        }
        output.extend_from_slice(&entry);
    }
    output.extend_from_slice(&0_u32.to_be_bytes());
    output.extend_from_slice(&value_payload);
    Ok(output)
}

pub(crate) fn exif_tiff_start(payload: &[u8]) -> Result<usize> {
    if payload.starts_with(b"II") || payload.starts_with(b"MM") {
        return Ok(0);
    }
    if payload.len() < 4 {
        return Err(invalid("HEIF Exif item lacks a TIFF offset prefix"));
    }
    let offset = usize::try_from(u32::from_be_bytes(
        payload[..4]
            .try_into()
            .map_err(|_| invalid("HEIF Exif item has an invalid TIFF offset"))?,
    ))
    .map_err(|_| invalid("HEIF Exif item TIFF offset exceeds usize"))?;
    for start in [offset, offset.saturating_add(4)] {
        if payload
            .get(start..)
            .is_some_and(|value| value.starts_with(b"II") || value.starts_with(b"MM"))
        {
            return Ok(start);
        }
    }
    Err(invalid("HEIF Exif item does not locate a TIFF header"))
}

/// Patch a raw HEIF Exif item payload with Apple MakerNote tag 84 and/or tag 25.
pub fn patch_exif_item_maker_apple(
    exif_payload: &[u8],
    tag84_dict: Option<&BTreeMap<String, i64>>,
    or_image_processing_flags: Option<u32>,
) -> Result<Vec<u8>> {
    let tiff_start = exif_tiff_start(exif_payload)?;
    let tiff = &exif_payload[tiff_start..];
    let existing = xdremux_format::exif_makernote(tiff)?;
    let patched_note =
        upsert_apple_makernote_tags(existing.as_deref(), tag84_dict, or_image_processing_flags)?;
    let patched_tiff = xdremux_format::replace_exif_makernote(Some(tiff), &patched_note)?;
    let mut output = exif_payload[..tiff_start].to_vec();
    output.extend_from_slice(&patched_tiff);
    Ok(output)
}

/// Read back Apple MakerNote tag 84 (`0x0054`) and tag 25 (`0x0019`) from a raw
/// HEIF Exif item payload.
pub fn read_exif_item_maker_apple_state(exif_payload: &[u8]) -> Result<MakerAppleStylesState> {
    let tiff_start = exif_tiff_start(exif_payload)?;
    let tiff = &exif_payload[tiff_start..];
    let Some(note) = xdremux_format::exif_makernote(tiff)? else {
        return Ok(MakerAppleStylesState::default());
    };
    if !note.starts_with(APPLE_MAKERNOTE_PREFIX) {
        return Ok(MakerAppleStylesState::default());
    }
    let endian = maker_note_byte_order(&note)?;

    let tag84_smart_style = match maker_note_entry(&note, APPLE_SMART_STYLE_EDIT_STATE_TAG)? {
        Some(entry) => {
            if entry.field_type != TIFF_TYPE_UNDEFINED {
                return Err(invalid("Apple MakerNote tag 84 is not TIFF_TYPE_UNDEFINED"));
            }
            let slice = &note[entry.value_offset..entry.value_offset + entry.value_length];
            Some(parse_bplist_int_dict(slice)?)
        }
        None => None,
    };

    let image_processing_flags = match maker_note_entry(&note, APPLE_IMAGE_PROCESSING_FLAGS_TAG)? {
        Some(entry) => {
            if !matches!(entry.field_type, TIFF_TYPE_LONG | TIFF_TYPE_SIGNED_LONG)
                || entry.item_count != 1
                || entry.value_length != 4
            {
                return Err(invalid(
                    "Apple MakerNote ImageProcessingFlags tag25 is not one 32-bit value",
                ));
            }
            Some(read_u32_at(&note, entry.value_offset, endian)?)
        }
        None => None,
    };

    Ok(MakerAppleStylesState {
        tag84_smart_style,
        image_processing_flags,
    })
}

/// Read back Apple MakerNote Styles/Texture state directly from a complete HEIF file.
pub fn read_heif_maker_apple_state(heif: &[u8]) -> Result<MakerAppleStylesState> {
    let scan = scan_top_level_boxes(heif)?;
    let meta_header = scan
        .boxes
        .iter()
        .find(|b| b.kind == META)
        .ok_or_else(|| invalid("HEIF has no meta box"))?;
    let parsed = parse_meta_box(heif, meta_header)?;
    let exif_items: Vec<_> = parsed
        .iinf
        .entries
        .iter()
        .filter(|e| e.item_type == Some(EXIF))
        .collect();
    if exif_items.is_empty() {
        return Ok(MakerAppleStylesState::default());
    }
    if exif_items.len() > 1 {
        return Err(invalid("HEIF contains multiple Exif items"));
    }
    let exif_id = exif_items[0].item_id;
    let location = parsed
        .iloc
        .entries
        .iter()
        .find(|e| e.item_id == exif_id)
        .ok_or_else(|| invalid("HEIF Exif item has no iloc entry"))?;
    let payload = read_item_payload(heif, location, parsed.idat.as_ref())?;
    read_exif_item_maker_apple_state(&payload)
}

/// Patch (or attach if absent) Apple MakerNote tag 84 / tag 25 on the Exif item
/// of a HEIF container while keeping every other item payload byte-for-byte intact.
pub fn patch_heif_exif_maker_apple(
    source: &[u8],
    tag84_dict: Option<&BTreeMap<String, i64>>,
    or_image_processing_flags: Option<u32>,
) -> Result<Vec<u8>> {
    let scan = scan_top_level_boxes(source)?;
    if !scan.trailing_range.is_empty() {
        return Err(invalid("HEIF source has trailing bytes"));
    }
    let meta_headers: Vec<_> = scan
        .boxes
        .iter()
        .filter(|b| b.kind == META)
        .cloned()
        .collect();
    if meta_headers.len() != 1 || !scan.boxes.iter().any(|b| b.kind == FTYP) {
        return Err(invalid("HEIF source requires one meta and an ftyp"));
    }
    let meta_header = &meta_headers[0];
    let parsed = parse_meta_box(source, meta_header)?;

    let mut infos = BTreeMap::new();
    let mut payloads = BTreeMap::new();
    let mut exif_id = None;
    for info in &parsed.iinf.entries {
        infos.insert(info.item_id, source[info.box_range.clone()].to_vec());
        let loc = parsed
            .iloc
            .entries
            .iter()
            .find(|e| e.item_id == info.item_id)
            .ok_or_else(|| invalid("HEIF source item has no iloc"))?;
        if loc.data_reference_index != 0 || loc.construction_method > 1 {
            return Err(invalid("HEIF source item is not local"));
        }
        let mut payload = read_item_payload(source, loc, parsed.idat.as_ref())?;
        if info.item_type == Some(EXIF) {
            if exif_id.replace(info.item_id).is_some() {
                return Err(invalid("HEIF source has multiple Exif items"));
            }
            payload = patch_exif_item_maker_apple(&payload, tag84_dict, or_image_processing_flags)?;
        }
        payloads.insert(info.item_id, payload);
    }

    let mut refs = parsed
        .iref
        .as_ref()
        .map_or_else(Vec::new, |r| r.entries.clone());

    // If the input HEIC had no Exif item at all, attach a minimal Exif item
    // carrying only the generated Apple MakerNote edit state (never inventing camera EXIF).
    if exif_id.is_none() {
        let new_id = infos
            .keys()
            .next_back()
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| invalid("HEIF Exif item ID overflows"))?;
        let note = upsert_apple_makernote_tags(None, tag84_dict, or_image_processing_flags)?;
        let tiff = xdremux_format::replace_exif_makernote(None, &note)?;
        let mut payload = vec![0_u8; 4];
        payload.extend_from_slice(&tiff);

        let mut body = new_id.to_be_bytes().to_vec();
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(EXIF.as_bytes());
        body.push(0);
        infos.insert(new_id, make_full_box(INFE, 3, 1, &body)?);
        payloads.insert(new_id, payload);
        let mut targets = vec![parsed.primary_item_id];
        if let Some(tmap) = parsed
            .iinf
            .entries
            .iter()
            .find(|e| e.item_type == Some(xdremux_format::FourCC::new(*b"tmap")))
        {
            targets.push(tmap.item_id);
        }
        refs.push(IrefEntry {
            kind: xdremux_format::FourCC::new(*b"cdsc"),
            from_item_id: new_id,
            to_item_ids: targets,
        });
    }

    let iinf = make_iinf_box(1, &infos.into_values().collect::<Vec<_>>())?;
    let iref = make_iref_box(1, &refs)?;
    let mut locations = Vec::new();
    let mut media = Vec::new();
    for (id, payload) in payloads {
        locations.push(IlocEntry {
            item_id: id,
            construction_method: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset: media.len() as u64,
                length: payload.len() as u64,
            }],
        });
        media.extend(payload);
    }

    let children = parse_boxes(source, meta_header.data_start + 4..meta_header.data_end)?;
    let build_meta = |locs: &[IlocEntry]| -> Result<Vec<u8>> {
        let iloc = make_iloc_box(2, 8, 8, 0, 0, locs)?;
        let mut body = source[meta_header.data_start..meta_header.data_start + 4].to_vec();
        for child in &children {
            match child.kind {
                IINF => body.extend_from_slice(&iinf),
                ILOC => body.extend_from_slice(&iloc),
                IREF => body.extend_from_slice(&iref),
                IDAT => continue,
                _ => body.extend_from_slice(&source[child.box_range()]),
            }
        }
        if !children.iter().any(|c| c.kind == IREF) && !refs.is_empty() {
            body.extend_from_slice(&iref);
        }
        Ok(make_box(META, &body)?)
    };

    let provisional = build_meta(&locations)?;
    let prefix_size: usize = scan
        .boxes
        .iter()
        .filter(|b| b.kind != MDAT)
        .map(|b| {
            if b.kind == META {
                provisional.len()
            } else {
                b.size
            }
        })
        .sum();
    let mdat_header = if media.len() as u64 + 8 > u64::from(u32::MAX) {
        16
    } else {
        8
    };
    for loc in &mut locations {
        loc.extents[0].offset = loc.extents[0]
            .offset
            .checked_add((prefix_size + mdat_header) as u64)
            .ok_or_else(|| invalid("HEIF Exif patch mdat offset overflows"))?;
    }
    let final_meta = build_meta(&locations)?;
    if final_meta.len() != provisional.len() {
        return Err(invalid("unstable meta size while patching MakerApple Exif"));
    }

    let mut output = Vec::new();
    for b in &scan.boxes {
        if b.kind == META {
            output.extend_from_slice(&final_meta);
        } else if b.kind != MDAT {
            output.extend_from_slice(&source[b.box_range()]);
        }
    }
    output.extend(make_box(MDAT, &media)?);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bplist_int_dict_round_trips_all_thirteen_smart_style_keys() {
        let dict: BTreeMap<String, i64> = [1, 0, 0, 1, 1, 1, 4, 0, 1, 1, 0, 0, 1]
            .into_iter()
            .enumerate()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let bytes = serialize_bplist_int_dict(&dict).unwrap();
        assert!(bytes.starts_with(b"bplist00"));
        let decoded = parse_bplist_int_dict(&bytes).unwrap();
        assert_eq!(decoded, dict);
    }

    #[test]
    fn upsert_creates_new_apple_makernote_and_merges_existing_tags() {
        let dict: BTreeMap<String, i64> = [("0", 1), ("6", 4), ("8", 1), ("12", 1)]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        let created = upsert_apple_makernote_tags(None, Some(&dict), None).unwrap();
        assert!(created.starts_with(APPLE_MAKERNOTE_PREFIX));

        let tiff = xdremux_format::replace_exif_makernote(None, &created).unwrap();
        let mut exif_item = vec![0_u8; 4];
        exif_item.extend_from_slice(&tiff);

        let state1 = read_exif_item_maker_apple_state(&exif_item).unwrap();
        assert_eq!(state1.tag84_smart_style.as_ref(), Some(&dict));
        assert_eq!(state1.image_processing_flags, None);

        // Now OR tag 25 flags without losing tag 84.
        let patched =
            patch_exif_item_maker_apple(&exif_item, None, Some(TEXTURE_IMAGE_PROCESSING_FLAGS))
                .unwrap();
        let state2 = read_exif_item_maker_apple_state(&patched).unwrap();
        assert_eq!(state2.tag84_smart_style.as_ref(), Some(&dict));
        assert_eq!(
            state2.image_processing_flags,
            Some(TEXTURE_IMAGE_PROCESSING_FLAGS)
        );
    }
}
