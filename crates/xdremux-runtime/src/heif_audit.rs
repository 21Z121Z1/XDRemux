//! Structured read-only HEIF item graph, Styles metadata, and Texture v3 plist audit.
//!
//! Replaces Python `scripts/diagnostics/inspect_oppo_heif.py` + `plistlib` in CI
//! verification with deterministic pure-Rust parsing backed by `xdremux-format`
//! and `xdremux-engine`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Serialize;
use xdremux_engine::{parse_binary_plist, PlistValue};
use xdremux_format::isobmff::{
    parse_boxes, parse_meta_box, scan_top_level_boxes, IlocEntry, ItemInfo, ParsedMeta,
    PropertyInfo, IDAT, META,
};
use xdremux_format::{Cursor, Endian, FourCC, Sha256};

use crate::{Result, RuntimeError};

const CONTEXT: &str = "HEIF graph audit";
const URI_FOURCC: FourCC = FourCC::new(*b"uri ");
const AUXC_FOURCC: FourCC = FourCC::new(*b"auxC");
const STYLE_METADATA_URI: &str = "tag:apple.com,2023:photo:metadata:styles";
const TEXTURE_METADATA_URI: &str = "tag:apple.com,2026:photo:metadata:texture_styles";

#[derive(Debug, Clone, Serialize)]
pub struct HeifItemAudit {
    pub id: u32,
    pub item_type: Option<String>,
    pub name: String,
    pub item_uri_type: Option<String>,
    pub construction_method: Option<u16>,
    pub payload_bytes: usize,
    pub payload_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeifReferenceAudit {
    pub kind: String,
    pub from: u32,
    pub to: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StyleMetadataAudit {
    pub version: Option<i64>,
    pub key1_bytes: usize,
    pub key1_sha256: Option<String>,
    pub key3_bytes: usize,
    pub key3_sha256: Option<String>,
    pub key3_is_identity_gtc: bool,
    pub baseline_exposure: Option<f64>,
    pub scene_type: Option<i64>,
    pub base_gain: Option<f64>,
    pub gain_dict_gain: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TexturePersonAudit {
    pub instance_mask_reference_key: Option<String>,
    pub face_pitch: Option<f64>,
    pub face_yaw: Option<f64>,
    pub face_roll: Option<f64>,
    pub image_stats_groups: Vec<String>,
    pub mattify_non_empty: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextureMetadataAudit {
    pub version: Option<i64>,
    pub preset: Option<String>,
    pub people: Vec<TexturePersonAudit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeifGraphAudit {
    pub schema_version: u32,
    pub bytes: usize,
    pub file_sha256: String,
    pub items: Vec<HeifItemAudit>,
    pub references: Vec<HeifReferenceAudit>,
    pub aux_types: Vec<String>,
    pub style_metadata: Option<StyleMetadataAudit>,
    pub texture_metadata: Option<TextureMetadataAudit>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn parse_infe_strings(data: &[u8], info: &ItemInfo) -> Result<(String, Option<String>)> {
    let header = parse_boxes(data, info.box_range.clone())
        .map_err(|e| RuntimeError::external(CONTEXT, e))?
        .into_iter()
        .next()
        .ok_or_else(|| RuntimeError::new(CONTEXT, "empty infe box"))?;
    let mut cursor = Cursor::bounded(data, header.payload_range(), Endian::Big, "audit infe")
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let version = cursor
        .read_u8()
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    cursor
        .skip(3)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    match version {
        2 => {
            cursor
                .skip(2 + 2 + 4)
                .map_err(|e| RuntimeError::external(CONTEXT, e))?;
        }
        3 => {
            cursor
                .skip(4 + 2 + 4)
                .map_err(|e| RuntimeError::external(CONTEXT, e))?;
        }
        _ => return Ok((String::new(), None)),
    }
    let name_bytes = cursor
        .read_c_string()
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let name = String::from_utf8_lossy(name_bytes).into_owned();
    let uri = if info.item_type == Some(URI_FOURCC) && cursor.remaining() > 0 {
        let raw_uri = cursor
            .read_c_string()
            .map_err(|e| RuntimeError::external(CONTEXT, e))?;
        Some(String::from_utf8_lossy(raw_uri).into_owned())
    } else {
        None
    };
    Ok((name, uri))
}

fn parse_auxc_type(data: &[u8], property: &PropertyInfo) -> Result<Option<String>> {
    if property.kind != AUXC_FOURCC {
        return Ok(None);
    }
    let header = parse_boxes(data, property.box_range.clone())
        .map_err(|e| RuntimeError::external(CONTEXT, e))?
        .into_iter()
        .next()
        .ok_or_else(|| RuntimeError::new(CONTEXT, "empty auxC box"))?;
    let mut cursor = Cursor::bounded(data, header.payload_range(), Endian::Big, "audit auxC")
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    cursor
        .skip(4)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let raw = cursor
        .read_c_string()
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    Ok(Some(String::from_utf8_lossy(raw).into_owned()))
}

fn resolve_iloc_payload(data: &[u8], entry: &IlocEntry, idat: Option<&[u8]>) -> Result<Vec<u8>> {
    if entry.data_reference_index != 0 {
        return Err(RuntimeError::new(
            CONTEXT,
            format!(
                "item {} uses external data_reference_index {}",
                entry.item_id, entry.data_reference_index
            ),
        ));
    }
    let backing = match entry.construction_method {
        0 => data,
        1 => idat.ok_or_else(|| {
            RuntimeError::new(
                CONTEXT,
                format!(
                    "item {} uses idat construction without an idat box",
                    entry.item_id
                ),
            )
        })?,
        other => {
            return Err(RuntimeError::new(
                CONTEXT,
                format!(
                    "item {} uses unsupported iloc construction_method {other}",
                    entry.item_id
                ),
            ));
        }
    };
    let mut out = Vec::new();
    for extent in &entry.extents {
        let start = entry
            .resolved_extent_offset(extent)
            .map_err(|e| RuntimeError::external(CONTEXT, e))?;
        let end = start
            .checked_add(extent.length)
            .ok_or_else(|| RuntimeError::new(CONTEXT, "iloc extent overflow"))?;
        let start = usize::try_from(start)
            .map_err(|_| RuntimeError::new(CONTEXT, "iloc extent start exceeds usize"))?;
        let end = usize::try_from(end)
            .map_err(|_| RuntimeError::new(CONTEXT, "iloc extent end exceeds usize"))?;
        let slice = backing.get(start..end).ok_or_else(|| {
            RuntimeError::new(
                CONTEXT,
                format!(
                    "item {} extent {start}..{end} exceeds backing length {}",
                    entry.item_id,
                    backing.len()
                ),
            )
        })?;
        out.extend_from_slice(slice);
    }
    Ok(out)
}

fn identity_gtc_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(516);
    out.extend_from_slice(&257_u16.to_le_bytes());
    for index in 0..256_u32 {
        let sample: u16 = if index == 0 {
            0
        } else if index == 255 {
            65534
        } else {
            let linear = f64::from(index) / 255.0;
            let encoded = if linear <= 0.003_130_8 {
                linear * 12.92
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (encoded * 65534.0).round() as u16
        };
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out.extend_from_slice(&65534_u16.to_le_bytes());
    out
}

fn plist_i64(value: &PlistValue) -> Option<i64> {
    match value {
        PlistValue::Integer(v) => Some(*v as i64),
        _ => None,
    }
}

fn plist_f64(value: &PlistValue) -> Option<f64> {
    match value {
        PlistValue::Real(v) => Some(*v),
        PlistValue::Integer(v) => Some((*v as i64) as f64),
        _ => None,
    }
}

fn parse_style_metadata(payload: &[u8]) -> Result<StyleMetadataAudit> {
    let PlistValue::Dictionary(dict) =
        parse_binary_plist(payload).map_err(|e| RuntimeError::external(CONTEXT, e))?
    else {
        return Err(RuntimeError::new(
            CONTEXT,
            "styleMetadata payload is not a binary plist dictionary",
        ));
    };
    let version = dict.get("0").and_then(plist_i64);
    let (key1_bytes, key1_sha256) = match dict.get("1") {
        Some(PlistValue::Data(bytes)) => (bytes.len(), Some(sha256_hex(bytes))),
        _ => (0, None),
    };
    let identity_gtc = identity_gtc_bytes();
    let (key3_bytes, key3_sha256, key3_is_identity_gtc) = match dict.get("3") {
        Some(PlistValue::Data(bytes)) => (
            bytes.len(),
            Some(sha256_hex(bytes)),
            bytes.as_slice() == identity_gtc.as_slice(),
        ),
        _ => (0, None, false),
    };
    let baseline_exposure = dict.get("4").and_then(plist_f64);
    let scene_type = dict.get("5").and_then(plist_i64);
    let base_gain = dict.get("h").and_then(plist_f64);
    let gain_dict_gain = match dict.get("i") {
        Some(PlistValue::Dictionary(inner)) => inner.get("Gain").and_then(plist_f64),
        _ => None,
    };
    Ok(StyleMetadataAudit {
        version,
        key1_bytes,
        key1_sha256,
        key3_bytes,
        key3_sha256,
        key3_is_identity_gtc,
        baseline_exposure,
        scene_type,
        base_gain,
        gain_dict_gain,
    })
}

fn plist_non_empty(value: &PlistValue) -> bool {
    match value {
        PlistValue::Dictionary(map) => !map.is_empty(),
        PlistValue::Array(items) => !items.is_empty(),
        PlistValue::Data(bytes) => !bytes.is_empty(),
        PlistValue::String(text) => !text.is_empty(),
        PlistValue::Bool(flag) => *flag,
        PlistValue::Integer(_) | PlistValue::Real(_) => true,
    }
}

fn parse_texture_metadata(payload: &[u8]) -> Result<TextureMetadataAudit> {
    let PlistValue::Dictionary(dict) =
        parse_binary_plist(payload).map_err(|e| RuntimeError::external(CONTEXT, e))?
    else {
        return Err(RuntimeError::new(
            CONTEXT,
            "texture_styles payload is not a binary plist dictionary",
        ));
    };
    let version = dict
        .get("TextureStylePeopleDataVersion")
        .and_then(plist_i64);
    let preset = match dict.get("Preset") {
        Some(PlistValue::String(s)) => Some(s.clone()),
        _ => None,
    };
    let mut people = Vec::new();
    if let Some(PlistValue::Array(entries)) = dict.get("TextureStylePostProcessedPeopleData") {
        for entry in entries {
            let PlistValue::Dictionary(person) = entry else {
                return Err(RuntimeError::new(
                    CONTEXT,
                    "TextureStylePostProcessedPeopleData entry is not a dictionary",
                ));
            };
            let instance_mask_reference_key = match person.get("instanceMaskReferenceKey") {
                Some(PlistValue::String(s)) => Some(s.clone()),
                _ => None,
            };
            let face_pitch = person.get("facePitch").and_then(plist_f64);
            let face_yaw = person.get("faceYaw").and_then(plist_f64);
            let face_roll = person.get("faceRoll").and_then(plist_f64);
            let (image_stats_groups, mattify_non_empty) = match person.get("imageStats") {
                Some(PlistValue::Dictionary(stats)) => (
                    stats.keys().cloned().collect::<Vec<_>>(),
                    stats.get("Mattify").is_some_and(plist_non_empty),
                ),
                _ => (Vec::new(), false),
            };
            people.push(TexturePersonAudit {
                instance_mask_reference_key,
                face_pitch,
                face_yaw,
                face_roll,
                image_stats_groups,
                mattify_non_empty,
            });
        }
    }
    Ok(TextureMetadataAudit {
        version,
        preset,
        people,
    })
}

fn find_meta_and_idat(data: &[u8]) -> Result<(ParsedMeta, Option<&[u8]>)> {
    let scan = scan_top_level_boxes(data).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let meta_header = scan
        .boxes
        .iter()
        .find(|box_header| box_header.kind == META)
        .ok_or_else(|| RuntimeError::new(CONTEXT, "HEIF file is missing top-level meta box"))?;
    let meta = parse_meta_box(data, meta_header).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let meta_children = parse_boxes(data, meta_header.data_start + 4..meta_header.data_end)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let idat = meta_children
        .iter()
        .find(|child| child.kind == IDAT)
        .and_then(|child| data.get(child.payload_range()));
    Ok((meta, idat))
}

/// Inspect a HEIF/HEIC byte buffer and return its structured item graph,
/// references, `auxC` properties, and parsed Styles/Texture binary plists.
pub fn inspect_heif_graph_bytes(data: &[u8]) -> Result<HeifGraphAudit> {
    let (meta, idat) = find_meta_and_idat(data)?;
    let iloc_by_id: BTreeMap<u32, &IlocEntry> = meta
        .iloc
        .entries
        .iter()
        .map(|entry| (entry.item_id, entry))
        .collect();

    let mut items = Vec::with_capacity(meta.iinf.entries.len());
    let mut style_metadata = None;
    let mut texture_metadata = None;
    let mut texture_item_count = 0usize;

    for info in &meta.iinf.entries {
        let (name, item_uri_type) = parse_infe_strings(data, info)?;
        let item_type = info.item_type.map(|kind| kind.to_string());
        let (construction_method, payload) = if let Some(entry) = iloc_by_id.get(&info.item_id) {
            let bytes = resolve_iloc_payload(data, entry, idat)?;
            (Some(entry.construction_method), Some(bytes))
        } else {
            (None, None)
        };

        let is_style_item = info.item_type == Some(URI_FOURCC)
            && (name == "styleMetadata" || item_uri_type.as_deref() == Some(STYLE_METADATA_URI));
        if is_style_item {
            let bytes = payload.as_deref().ok_or_else(|| {
                RuntimeError::new(CONTEXT, "styleMetadata item has no iloc entry")
            })?;
            style_metadata = Some(parse_style_metadata(bytes)?);
        }

        let is_texture_item = info.item_type == Some(URI_FOURCC)
            && item_uri_type.as_deref() == Some(TEXTURE_METADATA_URI);
        if is_texture_item {
            texture_item_count += 1;
            if texture_item_count > 1 {
                return Err(RuntimeError::new(
                    CONTEXT,
                    "HEIF file contains duplicate texture_styles metadata items",
                ));
            }
            let bytes = payload.as_deref().ok_or_else(|| {
                RuntimeError::new(CONTEXT, "texture_styles item has no iloc entry")
            })?;
            texture_metadata = Some(parse_texture_metadata(bytes)?);
        }

        let (payload_bytes, payload_sha256) = match payload {
            Some(ref bytes) => (bytes.len(), Some(sha256_hex(bytes))),
            None => (0, None),
        };
        items.push(HeifItemAudit {
            id: info.item_id,
            item_type,
            name,
            item_uri_type,
            construction_method,
            payload_bytes,
            payload_sha256,
        });
    }

    let references = meta
        .iref
        .as_ref()
        .map(|iref| {
            iref.entries
                .iter()
                .map(|entry| HeifReferenceAudit {
                    kind: entry.kind.to_string(),
                    from: entry.from_item_id,
                    to: entry.to_item_ids.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    let mut aux_types = Vec::new();
    for property in &meta.properties {
        if let Some(aux) = parse_auxc_type(data, property)? {
            aux_types.push(aux);
        }
    }

    Ok(HeifGraphAudit {
        schema_version: 1,
        bytes: data.len(),
        file_sha256: sha256_hex(data),
        items,
        references,
        aux_types,
        style_metadata,
        texture_metadata,
    })
}

/// Inspect a HEIF/HEIC file on disk without modifying it.
pub fn inspect_heif_graph(path: &Path) -> Result<HeifGraphAudit> {
    let data = fs::read(path).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    inspect_heif_graph_bytes(&data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xdremux_engine::serialize_binary_plist;
    use xdremux_format::isobmff::{
        make_box, make_full_box, make_iinf_box, make_iloc_box, make_infe_box, make_ipma_box,
        IlocEntry, IlocExtent, FTYP, IPCO, IPRP, MDAT,
    };

    fn make_synthetic_heif(
        version: u64,
        construction_method: u16,
        data_reference_index: u16,
        extra_extent_len: u64,
    ) -> Vec<u8> {
        let payload = serialize_binary_plist(PlistValue::Dictionary(BTreeMap::from([
            ("0".to_owned(), PlistValue::Integer(version)),
            ("1".to_owned(), PlistValue::Data(vec![0u8; 51840])),
            ("3".to_owned(), PlistValue::Data(vec![1u8; 516])),
            ("4".to_owned(), PlistValue::Real(0.25)),
            ("5".to_owned(), PlistValue::Integer(2)),
            ("h".to_owned(), PlistValue::Real(1.2)),
            (
                "i".to_owned(),
                PlistValue::Dictionary(BTreeMap::from([(
                    "Gain".to_owned(),
                    PlistValue::Real(1.5),
                )])),
            ),
        ])))
        .unwrap();

        let ftyp = make_box(FTYP, b"mif1\0\0\0\0mif1heic").unwrap();
        let hdlr_payload = [&[0u8; 4][..], b"pict", &[0u8; 13]].concat();
        let hdlr = make_full_box(FourCC::new(*b"hdlr"), 0, 0, &hdlr_payload).unwrap();
        let pitm = make_full_box(FourCC::new(*b"pitm"), 0, 0, &1_u16.to_be_bytes()).unwrap();
        let mut uri_infe_data = Vec::new();
        uri_infe_data.extend_from_slice(&1_u16.to_be_bytes());
        uri_infe_data.extend_from_slice(&0_u16.to_be_bytes());
        uri_infe_data.extend_from_slice(b"uri ");
        uri_infe_data.extend_from_slice(b"styleMetadata\0");
        uri_infe_data.extend_from_slice(STYLE_METADATA_URI.as_bytes());
        uri_infe_data.push(0);
        let infe = make_full_box(FourCC::new(*b"infe"), 2, 0, &uri_infe_data).unwrap();
        let iinf = make_iinf_box(0, &[infe]).unwrap();
        let iprp = make_box(
            IPRP,
            &[
                make_box(IPCO, &[]).unwrap(),
                make_ipma_box(0, 0, &[]).unwrap(),
            ]
            .concat(),
        )
        .unwrap();

        let build_with_offset = |offset: u64| {
            let iloc = make_iloc_box(
                1,
                4,
                4,
                4,
                0,
                &[IlocEntry {
                    item_id: 1,
                    construction_method,
                    data_reference_index,
                    base_offset: 0,
                    extents: vec![IlocExtent {
                        index: None,
                        offset,
                        length: payload.len() as u64 + extra_extent_len,
                    }],
                }],
            )
            .unwrap();
            let mut meta_children =
                [hdlr.clone(), pitm.clone(), iinf.clone(), iloc, iprp.clone()].concat();
            if construction_method == 1 {
                meta_children.extend_from_slice(&make_box(IDAT, &payload).unwrap());
            }
            let meta = make_full_box(META, 0, 0, &meta_children).unwrap();
            let mdat = if construction_method == 0 {
                make_box(MDAT, &payload).unwrap()
            } else {
                make_box(MDAT, b"").unwrap()
            };
            (
                ftyp.len() + meta.len() + 8,
                [ftyp.clone(), meta, mdat].concat(),
            )
        };

        let _ = make_infe_box; // silence unused if needed
        let (mdat_payload_offset, first) = build_with_offset(0);
        if construction_method == 0 {
            build_with_offset(mdat_payload_offset as u64).1
        } else {
            first
        }
    }

    #[test]
    fn file_backed_and_idat_backed_v15_parse_cleanly() {
        for method in [0_u16, 1_u16] {
            let bytes = make_synthetic_heif(15, method, 0, 0);
            let audit = inspect_heif_graph_bytes(&bytes).expect("valid v15 audit");
            let styles = audit.style_metadata.expect("styleMetadata parsed");
            assert_eq!(styles.version, Some(15));
            assert_eq!(styles.key1_bytes, 51840);
            assert_eq!(styles.key3_bytes, 516);
            assert!(!styles.key3_is_identity_gtc);
            assert_eq!(styles.baseline_exposure, Some(0.25));
            assert_eq!(styles.base_gain, Some(1.2));
            assert_eq!(styles.gain_dict_gain, Some(1.5));
        }
    }

    #[test]
    fn wrong_version_is_observable_and_external_or_truncated_extents_fail() {
        let v16 = make_synthetic_heif(16, 1, 0, 0);
        let audit = inspect_heif_graph_bytes(&v16).expect("valid v16 structure");
        assert_eq!(audit.style_metadata.unwrap().version, Some(16));

        let external = make_synthetic_heif(15, 0, 1, 0);
        let err = inspect_heif_graph_bytes(&external).unwrap_err();
        assert!(
            err.to_string().contains("external data_reference_index"),
            "{err}"
        );

        let truncated = make_synthetic_heif(15, 0, 0, 16);
        let err = inspect_heif_graph_bytes(&truncated).unwrap_err();
        assert!(err.to_string().contains("exceeds backing length"), "{err}");
    }
}
