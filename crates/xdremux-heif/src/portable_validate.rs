//! Pure-Rust cross-platform structural validators for Apple Portrait and
//! Photographic Styles + Texture Styles HEIC outputs.
//!
//! These checks verify ISO-BMFF item graphs, auxiliary URIs, depth subtype
//! payloads, Main10 4:2:0 Linear Thumbnail VUI/profile, binary plists, XMP
//! descriptors, and Apple MakerNote tag 84 / tag 25 bytes without calling Apple
//! frameworks. Callers report these results honestly as `portable-structural`.

use std::collections::{BTreeMap, BTreeSet};

use xdremux_format::exif::read_item_payload;
use xdremux_format::isobmff::{
    parse_boxes, parse_meta_box, scan_top_level_boxes, ParsedMeta, FTYP, META,
};
use xdremux_format::{hvcc_vui_color, parse_hvcc_profile, ChromaSampling, FourCC, HevcVuiColor};

use crate::error::{HeifError, Result};
use crate::maker_apple::{
    read_heif_maker_apple_state, MakerAppleStylesState, TEXTURE_IMAGE_PROCESSING_FLAGS,
};
use crate::semantic::{auxiliary_type_bytes, AppleSemanticMatteRole, DISPARITY_AUXILIARY_TYPE};
use crate::texture::TEXTURE_METADATA_URI;

const AUXC: FourCC = FourCC::new(*b"auxC");
const AUXL: FourCC = FourCC::new(*b"auxl");
const CDSC: FourCC = FourCC::new(*b"cdsc");
const HVCC: FourCC = FourCC::new(*b"hvcC");
const MIME: FourCC = FourCC::new(*b"mime");
const TMAP: FourCC = FourCC::new(*b"tmap");
const URI: FourCC = FourCC::new(*b"uri ");

const STYLE_METADATA_URI: &str = "tag:apple.com,2023:photo:metadata:styles";
const LINEAR_THUMBNAIL_AUX_TYPE: &str = "tag:apple.com,2023:photo:aux:linearthumbnail";
const STYLE_DELTA_AUX_TYPE: &str = "tag:apple.com,2023:photo:aux:styledeltamap";

fn invalid(msg: impl Into<String>) -> HeifError {
    HeifError::invalid(msg)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortablePortraitValidationFacts {
    pub has_hdr_gain_map: bool,
    pub disparity_item_id: u32,
    pub disparity_subtype_len: usize,
    pub has_focus_xmp: bool,
    pub semantic_roles: BTreeSet<AppleSemanticMatteRole>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableStylesValidationFacts {
    pub has_styles_metadata: bool,
    pub has_texture_metadata: bool,
    pub linear_thumbnail_width: u32,
    pub linear_thumbnail_height: u32,
    pub styles_semantic_roles: BTreeSet<AppleSemanticMatteRole>,
    pub texture_aux_count: usize,
    pub maker_apple: MakerAppleStylesState,
}

fn parse_heif_meta(data: &[u8]) -> Result<ParsedMeta> {
    let scan = scan_top_level_boxes(data)?;
    if !scan.boxes.iter().any(|b| b.kind == FTYP) {
        return Err(invalid("HEIF container is missing ftyp"));
    }
    let meta_header = scan
        .boxes
        .iter()
        .find(|b| b.kind == META)
        .ok_or_else(|| invalid("HEIF container is missing meta"))?;
    Ok(parse_meta_box(data, meta_header)?)
}

fn item_auxc<'a>(
    data: &'a [u8],
    meta: &ParsedMeta,
    item_id: u32,
) -> Result<Option<(&'a [u8], &'a [u8])>> {
    let Some(entry) = meta.ipma.entries.iter().find(|e| e.item_id == item_id) else {
        return Ok(None);
    };
    for assoc in &entry.associations {
        if assoc.property_index == 0 {
            continue;
        }
        if let Some(prop) = meta
            .properties
            .iter()
            .find(|p| p.index == u32::from(assoc.property_index) && p.kind == AUXC)
        {
            return Ok(Some(auxiliary_type_bytes(data, prop)?));
        }
    }
    Ok(None)
}

fn read_payload_by_id(data: &[u8], meta: &ParsedMeta, item_id: u32) -> Result<Vec<u8>> {
    let loc = meta
        .iloc
        .entries
        .iter()
        .find(|e| e.item_id == item_id)
        .ok_or_else(|| invalid(format!("HEIF item {item_id} has no iloc entry")))?;
    Ok(read_item_payload(data, loc, meta.idat.as_ref())?)
}

/// Structurally validate a Portrait HEIC (HDR or pure SDR) purely in Rust.
pub fn validate_portable_portrait_heif(data: &[u8]) -> Result<PortablePortraitValidationFacts> {
    validate_portrait(data, None)
}

/// Require precisely the credible subject and hair planes from a captured
/// OPPO depth resource. An empty set is legal only for this profile.
pub fn validate_portable_oppo_portrait_heif(
    data: &[u8],
    subject: bool,
    hair: bool,
) -> Result<PortablePortraitValidationFacts> {
    let roles = [
        subject.then_some(AppleSemanticMatteRole::PortraitEffects),
        hair.then_some(AppleSemanticMatteRole::Hair),
    ]
    .into_iter()
    .flatten()
    .collect();
    validate_portrait(data, Some(roles))
}

fn validate_portrait(
    data: &[u8],
    captured: Option<BTreeSet<AppleSemanticMatteRole>>,
) -> Result<PortablePortraitValidationFacts> {
    let meta = parse_heif_meta(data)?;
    let has_hdr_gain_map = meta.iinf.entries.iter().any(|e| e.item_type == Some(TMAP));
    if has_hdr_gain_map {
        let _ = crate::validate_gain_map_semantics(data)?;
    }

    let iref = meta
        .iref
        .as_ref()
        .ok_or_else(|| invalid("Portrait HEIF has no iref box"))?;

    let mut disparity_item = None;
    let mut disparity_subtype_len = 0_usize;
    let mut semantic_roles = BTreeSet::new();

    for edge in iref.entries.iter().filter(|e| e.kind == AUXL) {
        // A single captured plane can also describe the ISO tone-mapped image.
        if captured.is_some()
            && (!edge.to_item_ids.contains(&meta.primary_item_id)
                || edge.to_item_ids.iter().any(|id| {
                    *id != meta.primary_item_id
                        && !meta
                            .iinf
                            .entries
                            .iter()
                            .any(|e| e.item_id == *id && e.item_type == Some(TMAP))
                }))
        {
            return Err(invalid("OPPO portrait auxiliary has an invalid master"));
        }
        let Some((uri, subtype)) = item_auxc(data, &meta, edge.from_item_id)? else {
            continue;
        };
        if uri == DISPARITY_AUXILIARY_TYPE.as_bytes() {
            if disparity_item.replace(edge.from_item_id).is_some() {
                return Err(invalid("Portrait HEIF contains duplicate disparity items"));
            }
            if subtype.len() < 16 {
                return Err(invalid(
                    "Portrait disparity auxC lacks depth_representation_info subtype",
                ));
            }
            disparity_subtype_len = subtype.len();
            // Verify disparity payload and its XMP descriptor exist and are non-empty.
            let payload = read_payload_by_id(data, &meta, edge.from_item_id)?;
            if payload.is_empty() {
                return Err(invalid("Portrait disparity HEVC payload is empty"));
            }
            let xmp_id = iref
                .entries
                .iter()
                .find(|r| r.kind == CDSC && r.to_item_ids.contains(&edge.from_item_id))
                .map(|r| r.from_item_id)
                .ok_or_else(|| invalid("Portrait disparity lacks XMP cdsc descriptor"))?;
            let xmp = read_payload_by_id(data, &meta, xmp_id)?;
            let xmp_str = std::str::from_utf8(&xmp)
                .map_err(|_| invalid("Portrait disparity XMP is not UTF-8"))?;
            if !xmp_str.contains("depthData:") || !xmp_str.contains("apdi:FloatMaxValue") {
                return Err(invalid(
                    "Portrait disparity XMP lacks depthData or apdi bounds",
                ));
            }
        } else if let Some(role) = AppleSemanticMatteRole::ALL
            .iter()
            .copied()
            .find(|r| r.auxiliary_type().as_bytes() == uri)
        {
            let payload = read_payload_by_id(data, &meta, edge.from_item_id)?;
            if payload.is_empty() {
                return Err(invalid("Portrait semantic matte payload is empty"));
            }
            if !semantic_roles.insert(role) {
                return Err(invalid("duplicate Portrait semantic matte"));
            }
        }
    }

    let disparity_item_id =
        disparity_item.ok_or_else(|| invalid("Portrait HEIF is missing disparity auxiliary"))?;

    if let Some(expected) = &captured {
        if !has_hdr_gain_map || *expected != semantic_roles {
            return Err(invalid(
                "OPPO Portrait lost HDR or changed the source matte set",
            ));
        }
    } else {
        let required_portrait_roles = [
            AppleSemanticMatteRole::PortraitEffects,
            AppleSemanticMatteRole::Skin,
            AppleSemanticMatteRole::Hair,
            AppleSemanticMatteRole::Teeth,
            AppleSemanticMatteRole::Glasses,
        ];
        for role in required_portrait_roles {
            if !semantic_roles.contains(&role) {
                return Err(invalid(format!(
                    "Portrait HEIF is missing required semantic matte {role:?}"
                )));
            }
        }
    }
    // Check MWG-RS Focus region XMP anywhere in MIME cdsc items describing primary (or tmap).
    let mut has_focus_xmp = false;
    for item in meta
        .iinf
        .entries
        .iter()
        .filter(|e| e.item_type == Some(MIME))
    {
        if captured.is_some()
            && !iref.entries.iter().any(|edge| {
                edge.kind == CDSC
                    && edge.from_item_id == item.item_id
                    && edge.to_item_ids.contains(&meta.primary_item_id)
            })
        {
            continue;
        }
        if let Ok(payload) = read_payload_by_id(data, &meta, item.item_id) {
            if let Ok(text) = std::str::from_utf8(&payload) {
                if text.contains("mwg-rs:Regions")
                    && (text.contains("<mwg-rs:Type>Focus</mwg-rs:Type>")
                        || text.contains("mwg-rs:Type=\"Focus\""))
                {
                    has_focus_xmp = true;
                    break;
                }
            }
        }
    }
    if !has_focus_xmp {
        return Err(invalid("Portrait HEIF is missing Focus XMP descriptor"));
    }

    Ok(PortablePortraitValidationFacts {
        has_hdr_gain_map,
        disparity_item_id,
        disparity_subtype_len,
        has_focus_xmp,
        semantic_roles,
    })
}

/// Structurally validate a combined Photographic Styles + Texture Styles HDR
/// HEIC purely in Rust (verifies HDR gain map, Styles v15 plist, Main10 4:2:0
/// Linear Thumbnail, Style Delta Map, 3 Styles mattes, Texture v3 plist,
/// MakerApple tag 84 dict, and MakerApple tag 25 flags).
pub fn validate_portable_styles_and_texture_heif(
    data: &[u8],
    expected_tag84: &BTreeMap<String, i64>,
) -> Result<PortableStylesValidationFacts> {
    let _ = crate::validate_gain_map_semantics(data)?;
    let meta = parse_heif_meta(data)?;
    let iref = meta
        .iref
        .as_ref()
        .ok_or_else(|| invalid("Styles HEIF has no iref box"))?;

    let mut has_styles_metadata = false;
    let mut has_texture_metadata = false;
    for item in meta
        .iinf
        .entries
        .iter()
        .filter(|e| e.item_type == Some(URI))
    {
        let raw = &data[item.box_range.clone()];
        let payload = read_payload_by_id(data, &meta, item.item_id)?;
        if raw
            .windows(STYLE_METADATA_URI.len())
            .any(|w| w == STYLE_METADATA_URI.as_bytes())
        {
            if !payload.starts_with(b"bplist00") {
                return Err(invalid("Styles metadata payload is not a binary plist"));
            }
            has_styles_metadata = true;
        }
        if raw
            .windows(TEXTURE_METADATA_URI.len())
            .any(|w| w == TEXTURE_METADATA_URI.as_bytes())
        {
            if !payload.starts_with(b"bplist00") {
                return Err(invalid("Texture metadata payload is not a binary plist"));
            }
            has_texture_metadata = true;
        }
    }
    if !has_styles_metadata {
        return Err(invalid(
            "HEIF is missing Photographic Styles metadata plist",
        ));
    }
    if !has_texture_metadata {
        return Err(invalid("HEIF is missing Texture Styles metadata plist"));
    }

    let mut has_delta_map = false;
    let mut linear_thumb_dims = None;
    let mut styles_semantic_roles = BTreeSet::new();
    let mut texture_aux_count = 0_usize;

    for edge in iref.entries.iter().filter(|e| e.kind == AUXL) {
        let Some((uri, _)) = item_auxc(data, &meta, edge.from_item_id)? else {
            continue;
        };
        if uri == STYLE_DELTA_AUX_TYPE.as_bytes() {
            has_delta_map = true;
        } else if uri == LINEAR_THUMBNAIL_AUX_TYPE.as_bytes() {
            let entry = meta
                .ipma
                .entries
                .iter()
                .find(|e| e.item_id == edge.from_item_id)
                .ok_or_else(|| invalid("Linear Thumbnail has no ipma"))?;
            let hvcc_prop = entry
                .associations
                .iter()
                .filter_map(|a| {
                    meta.properties
                        .iter()
                        .find(|p| p.index == u32::from(a.property_index) && p.kind == HVCC)
                })
                .next()
                .ok_or_else(|| invalid("Linear Thumbnail has no hvcC property"))?;
            let raw_hvcc = &data[hvcc_prop.box_range.clone()];
            let boxes = parse_boxes(raw_hvcc, 0..raw_hvcc.len())?;
            let [hvcc_box] = boxes.as_slice() else {
                return Err(invalid("Linear Thumbnail has malformed hvcC box"));
            };
            let hvcc_payload = &raw_hvcc[hvcc_box.payload_range()];
            let profile = parse_hvcc_profile(hvcc_payload)?;
            let vui = hvcc_vui_color(hvcc_payload)?;
            if !matches!(profile.general_profile_idc, 2 | 4)
                || profile.chroma_sampling != ChromaSampling::Yuv420
                || profile.luma_bit_depth != 10
                || profile.chroma_bit_depth != 10
                || vui
                    != Some(HevcVuiColor {
                        full_range: false,
                        primaries: 1,
                        transfer: 1,
                        matrix: 6,
                    })
            {
                return Err(invalid(
                    "Linear Thumbnail does not match Main10 4:2:0 limited BT.709/SMPTE-170M contract",
                ));
            }
            let payload = read_payload_by_id(data, &meta, edge.from_item_id)?;
            if payload.is_empty() {
                return Err(invalid("Linear Thumbnail payload is empty"));
            }
            // Extract width/height from ispe if present
            let ispe_prop = entry.associations.iter().find_map(|a| {
                meta.properties.iter().find(|p| {
                    p.index == u32::from(a.property_index) && p.kind == FourCC::new(*b"ispe")
                })
            });
            let (w, h) = if let Some(prop) = ispe_prop {
                let raw = &data[prop.box_range.clone()];
                if raw.len() >= 20 {
                    (
                        u32::from_be_bytes(raw[12..16].try_into().unwrap()),
                        u32::from_be_bytes(raw[16..20].try_into().unwrap()),
                    )
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };
            linear_thumb_dims = Some((w, h));
        } else if let Some(role) = AppleSemanticMatteRole::ALL
            .iter()
            .copied()
            .find(|r| r.auxiliary_type().as_bytes() == uri)
        {
            styles_semantic_roles.insert(role);
        } else if uri.starts_with(b"tag:apple.com,2026:photo:aux:") {
            texture_aux_count += 1;
        }
    }

    if !has_delta_map {
        return Err(invalid("Styles HEIF is missing Style Delta Map"));
    }
    let (linear_thumbnail_width, linear_thumbnail_height) = linear_thumb_dims
        .ok_or_else(|| invalid("Styles HEIF is missing Main10 Linear Thumbnail"))?;

    for required in [
        AppleSemanticMatteRole::PortraitEffects,
        AppleSemanticMatteRole::Skin,
        AppleSemanticMatteRole::Sky,
    ] {
        if !styles_semantic_roles.contains(&required) {
            return Err(invalid(format!(
                "Styles HEIF is missing required semantic matte {required:?}"
            )));
        }
    }

    let maker_apple = read_heif_maker_apple_state(data)?;
    if maker_apple.tag84_smart_style.as_ref() != Some(expected_tag84) {
        return Err(invalid(
            "Styles HEIF MakerApple tag 84 does not match generated edit state",
        ));
    }
    let flags = maker_apple
        .image_processing_flags
        .ok_or_else(|| invalid("Styles HEIF MakerApple tag 25 ImageProcessingFlags is missing"))?;
    if flags & TEXTURE_IMAGE_PROCESSING_FLAGS != TEXTURE_IMAGE_PROCESSING_FLAGS {
        return Err(invalid(
            "Styles HEIF MakerApple tag 25 lacks required Styles + Texture flags",
        ));
    }

    Ok(PortableStylesValidationFacts {
        has_styles_metadata,
        has_texture_metadata,
        linear_thumbnail_width,
        linear_thumbnail_height,
        styles_semantic_roles,
        texture_aux_count,
        maker_apple,
    })
}
