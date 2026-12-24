//! Read embedded Styles resources without changing their payloads or the source.
use std::collections::BTreeSet;
use xdremux_format::isobmff::{
    make_box, make_full_box, make_iinf_box, make_iloc_box, make_infe_box, make_ipma_box,
    make_iref_box, make_pitm_box, parse_boxes, parse_meta_box, IlocEntry, IlocExtent, ParsedMeta,
};
use xdremux_format::FourCC;

use crate::error::Result;
use crate::graph::invalid;

const STYLE_URI: &[u8] = b"tag:apple.com,2023:photo:metadata:styles\0";
const LINEAR_URI: &[u8] = b"tag:apple.com,2023:photo:aux:linearthumbnail\0";
const DELTA_URI: &[u8] = b"tag:apple.com,2023:photo:aux:styledeltamap\0";

#[derive(Debug)]
pub struct StyleDisplayMatte {
    pub item_id: u32,
    pub uri: &'static str,
    pub foreground_proxy: bool,
    pub heif: Vec<u8>,
}

fn exact_auxiliary_uri(source: &[u8], range: std::ops::Range<usize>, uri: &[u8]) -> bool {
    let Ok(boxes) = parse_boxes(source, range) else {
        return false;
    };
    let Some(property) = boxes.first() else {
        return false;
    };
    let Some(payload) = source.get(property.data_start + 4..property.data_end) else {
        return false;
    };
    let Some(terminator) = payload.iter().position(|b| *b == 0) else {
        return false;
    };
    &payload[..terminator] == uri.strip_suffix(&[0]).unwrap_or(uri)
}

/// Exact, primary-linked roles. Legacy portrait is an explicitly declared
/// foreground proxy; sky and newer skin variants are never implicit aliases.
pub fn extract_style_display_mattes(
    source: &[u8],
) -> Result<(Option<StyleDisplayMatte>, Option<StyleDisplayMatte>)> {
    let roots = parse_boxes(source, 0..source.len())?;
    let mut metas = roots.iter().filter(|b| b.kind == FourCC::new(*b"meta"));
    let root = metas
        .next()
        .ok_or_else(|| invalid("missing HEIF meta box"))?;
    if metas.next().is_some() {
        return Err(invalid("ambiguous HEIF meta box"));
    }
    let meta = parse_meta_box(source, root)?;
    let children = parse_boxes(source, root.data_start + 4..root.data_end)?;
    let hdlr = children
        .iter()
        .find(|b| b.kind == FourCC::new(*b"hdlr"))
        .ok_or_else(|| invalid("missing HEIF handler"))?;
    let select = |uri: &'static str, proxy: bool| -> Result<Option<StyleDisplayMatte>> {
        let mut terminated = uri.as_bytes().to_vec();
        terminated.push(0);
        let mut ids = meta.ipma.entries.iter().filter_map(|entry| {
            let matches = entry.associations.iter().any(|a| {
                meta.properties.iter().any(|p| {
                    p.index == u32::from(a.property_index)
                        && p.kind == FourCC::new(*b"auxC")
                        && exact_auxiliary_uri(source, p.box_range.clone(), &terminated)
                })
            });
            (matches && linked(&meta, entry.item_id, b"auxl")).then_some(entry.item_id)
        });
        let Some(id) = ids.next() else {
            return Ok(None);
        };
        if ids.next().is_some() {
            return Err(invalid(format!("ambiguous primary-linked matte {uri}")));
        }
        Ok(Some(StyleDisplayMatte {
            item_id: id,
            uri,
            foreground_proxy: proxy,
            heif: standalone_auxiliary(source, &meta, id, &source[hdlr.box_range()])?,
        }))
    };
    let skin = select("urn:com:apple:photo:2019:aux:semanticskinmatte", false)?;
    let foreground = match select("tag:apple.com,2026:photo:aux:semanticpersonmatte", false)? {
        Some(m) => Some(m),
        None => select("urn:com:apple:photo:2018:aux:portraiteffectsmatte", true)?,
    };
    Ok((skin, foreground))
}

#[derive(Debug)]
pub struct StyleReconstructionResources {
    pub metadata: Vec<u8>,
    /// Standalone auxiliary image graph, with original coded bytes and colour
    /// properties. Other images and alternative groups cannot override pitm.
    pub linear_thumbnail_heif: Vec<u8>,
    pub delta_map_heif: Vec<u8>,
    pub metadata_item_id: u32,
    pub linear_thumbnail_item_id: u32,
    pub delta_map_item_id: u32,
}

fn unique(mut ids: impl Iterator<Item = u32>, context: &str) -> Result<u32> {
    let id = ids
        .next()
        .ok_or_else(|| invalid(format!("missing {context}")))?;
    if ids.next().is_some() {
        return Err(invalid(format!("ambiguous {context}")));
    }
    Ok(id)
}

fn linked(meta: &ParsedMeta, id: u32, kind: &[u8; 4]) -> bool {
    meta.iref.as_ref().is_some_and(|refs| {
        refs.entries.iter().any(|r| {
            r.kind == FourCC::new(*kind)
                && r.from_item_id == id
                && r.to_item_ids.contains(&meta.primary_item_id)
        })
    })
}

fn auxiliary(source: &[u8], meta: &ParsedMeta, uri: &[u8]) -> Result<u32> {
    unique(
        meta.ipma.entries.iter().filter_map(|entry| {
            let matches = entry.associations.iter().any(|a| {
                meta.properties.iter().any(|p| {
                    p.index == u32::from(a.property_index)
                        && p.kind == FourCC::new(*b"auxC")
                        && exact_auxiliary_uri(source, p.box_range.clone(), uri)
                })
            });
            (matches && linked(meta, entry.item_id, b"auxl")).then_some(entry.item_id)
        }),
        std::str::from_utf8(uri).unwrap_or("Styles auxiliary image"),
    )
}

fn image_ids(meta: &ParsedMeta, root: u32) -> BTreeSet<u32> {
    let mut ids = BTreeSet::from([root]);
    loop {
        let before = ids.len();
        if let Some(refs) = &meta.iref {
            for r in &refs.entries {
                if r.kind == FourCC::new(*b"dimg") && ids.contains(&r.from_item_id) {
                    ids.extend(&r.to_item_ids);
                }
            }
        }
        if before == ids.len() {
            return ids;
        }
    }
}

fn standalone_auxiliary(source: &[u8], meta: &ParsedMeta, id: u32, hdlr: &[u8]) -> Result<Vec<u8>> {
    let ids = image_ids(meta, id);
    let mut mdat = Vec::new();
    let mut entries = Vec::new();
    let mut infos = Vec::new();
    for item_id in &ids {
        let item = meta
            .iinf
            .entries
            .iter()
            .find(|i| i.item_id == *item_id)
            .ok_or_else(|| invalid("auxiliary references a missing image"))?;
        let location = meta
            .iloc
            .entries
            .iter()
            .find(|i| i.item_id == *item_id)
            .ok_or_else(|| invalid("auxiliary image has no location"))?;
        let bytes = crate::validation::item_payload(source, meta.idat.as_ref(), location)?;
        entries.push(IlocEntry {
            item_id: *item_id,
            construction_method: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset: mdat.len() as u64,
                length: bytes.len() as u64,
            }],
        });
        mdat.extend(bytes);
        infos.push(make_infe_box(
            *item_id,
            item.item_type
                .ok_or_else(|| invalid("unknown auxiliary item type"))?,
            u32::from(*item_id != id),
        )?);
    }
    let mut associations = meta
        .ipma
        .entries
        .iter()
        .filter(|e| ids.contains(&e.item_id))
        .cloned()
        .collect::<Vec<_>>();
    for entry in &mut associations {
        entry.associations.retain(|a| {
            !meta.properties.iter().any(|p| {
                p.index == u32::from(a.property_index)
                    && [*b"auxC", *b"irot", *b"imir"].contains(p.kind.as_bytes())
            })
        });
    }
    let refs = meta
        .iref
        .as_ref()
        .map(|r| {
            r.entries
                .iter()
                .filter(|r| r.kind == FourCC::new(*b"dimg") && ids.contains(&r.from_item_id))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let props = meta
        .properties
        .iter()
        .flat_map(|p| source[p.box_range.clone()].iter().copied())
        .collect::<Vec<_>>();
    let mut iprp = make_box(FourCC::new(*b"ipco"), &props)?;
    iprp.extend(make_ipma_box(1, 1, &associations)?);
    let iprp = make_box(FourCC::new(*b"iprp"), &iprp)?;
    let ftyp = make_box(FourCC::new(*b"ftyp"), b"heic\0\0\0\0mif1heic")?;
    let build = |locations: &[IlocEntry]| -> Result<Vec<u8>> {
        let mut p = hdlr.to_vec();
        p.extend(make_pitm_box(1, id)?);
        p.extend(make_iloc_box(2, 8, 8, 0, 0, locations)?);
        p.extend(make_iinf_box(1, &infos)?);
        p.extend(&iprp);
        p.extend(make_iref_box(1, &refs)?);
        Ok(make_full_box(FourCC::new(*b"meta"), 0, 0, &p)?)
    };
    let offset = (ftyp.len() + build(&entries)?.len() + 8) as u64;
    for entry in &mut entries {
        entry.extents[0].offset += offset;
    }
    let mut result = ftyp;
    result.extend(build(&entries)?);
    result.extend(make_box(FourCC::new(*b"mdat"), &mdat)?);
    Ok(result)
}

/// Source-independent byte representation of the compressed SDR image tree and
/// its properties. Location offsets and association flags do not affect pixels.
pub fn primary_image_signature(source: &[u8]) -> Result<Vec<u8>> {
    let roots = xdremux_format::isobmff::scan_top_level_boxes(source)?.boxes;
    let root = roots
        .iter()
        .find(|r| r.kind == FourCC::new(*b"meta"))
        .ok_or_else(|| invalid("missing meta"))?;
    let meta = parse_meta_box(source, root)?;
    let mut result = Vec::new();
    for id in image_ids(&meta, meta.primary_item_id) {
        result.extend(id.to_be_bytes());
        let e = meta
            .iloc
            .entries
            .iter()
            .find(|e| e.item_id == id)
            .ok_or_else(|| invalid("missing primary image location"))?;
        let data = crate::validation::item_payload(source, meta.idat.as_ref(), e)?;
        result.extend((data.len() as u64).to_be_bytes());
        result.extend(data);
        if let Some(a) = meta.ipma.entries.iter().find(|a| a.item_id == id) {
            for a in &a.associations {
                let p = meta
                    .properties
                    .iter()
                    .find(|p| p.index == u32::from(a.property_index))
                    .ok_or_else(|| invalid("missing primary property"))?;
                result.extend(&source[p.box_range.clone()]);
            }
        }
    }
    Ok(result)
}

/// Validate the coded thumbnail that supplies Route A's Apple Log samples.
pub fn validate_deltm_linear_thumbnail(
    thumbnail: &[u8],
    primary: crate::PrimaryCodedGeometry,
) -> Result<crate::PrimaryCodedGeometry> {
    use crate::graph::{property_index_of_kind, HVC1, HVCC};
    use xdremux_format::isobmff::META;
    let boxes = parse_boxes(thumbnail, 0..thumbnail.len())?;
    let header = crate::graph::one_top_level(&boxes, META, "LinearThumbnail meta")?;
    let meta = parse_meta_box(thumbnail, header)?;
    let size = crate::orientation::coded_geometry(thumbnail, &meta)?;
    if !matches!((size.width, size.height), (1024, 768) | (768, 1024)) {
        return Err(invalid(format!(
            "LinearThumbnail must be 1024×768 in the coded orientation, got {}×{}",
            size.width, size.height
        )));
    }
    crate::orientation::require_coded_aspect(
        primary.width,
        primary.height,
        size.width,
        size.height,
        "LinearThumbnail",
    )?;
    let images = image_ids(&meta, meta.primary_item_id);
    let mut coded = false;
    for item in &meta.iinf.entries {
        if item.item_type != Some(HVC1) || !images.contains(&item.item_id) {
            continue;
        }
        let hvcc = property_index_of_kind(&meta, item.item_id, HVCC)
            .and_then(|index| meta.properties.iter().find(|p| p.index == u32::from(index)))
            .ok_or_else(|| invalid("LinearThumbnail has no HEVC configuration"))?;
        let boxes = parse_boxes(thumbnail, hvcc.box_range.clone())?;
        let header = crate::graph::one_top_level(&boxes, HVCC, "LinearThumbnail hvcC")?;
        let profile = xdremux_format::parse_hvcc_profile(&thumbnail[header.payload_range()])?;
        if profile.luma_bit_depth != 10 || profile.chroma_bit_depth != 10 {
            return Err(invalid("LinearThumbnail requires 10-bit Apple Log samples"));
        }
        coded = true;
    }
    if !coded {
        return Err(invalid("LinearThumbnail has no coded HEVC image"));
    }
    Ok(size)
}

pub fn extract_style_reconstruction_resources(
    source: &[u8],
) -> Result<StyleReconstructionResources> {
    let roots = parse_boxes(source, 0..source.len())?;
    let mut metas = roots.iter().filter(|b| b.kind == FourCC::new(*b"meta"));
    let root = metas
        .next()
        .ok_or_else(|| invalid("missing HEIF meta box"))?;
    if metas.next().is_some() {
        return Err(invalid("ambiguous HEIF meta box"));
    }
    let meta = parse_meta_box(source, root)?;
    let metadata_item_id = unique(
        meta.iinf.entries.iter().filter_map(|item| {
            (item.item_type == Some(FourCC::new(*b"uri "))
                && source[item.box_range.clone()].ends_with(STYLE_URI)
                && linked(&meta, item.item_id, b"cdsc"))
            .then_some(item.item_id)
        }),
        "Photographic Styles metadata linked to the primary",
    )?;
    let mut entries = meta
        .iloc
        .entries
        .iter()
        .filter(|e| e.item_id == metadata_item_id);
    let entry = entries
        .next()
        .ok_or_else(|| invalid("Styles metadata has no location"))?;
    if entries.next().is_some() {
        return Err(invalid("duplicate Styles metadata location"));
    }
    let metadata = crate::validation::item_payload(source, meta.idat.as_ref(), entry)?;
    let children = parse_boxes(source, root.data_start + 4..root.data_end)?;
    let hdlr = children
        .iter()
        .find(|b| b.kind == FourCC::new(*b"hdlr"))
        .ok_or_else(|| invalid("missing HEIF handler"))?;
    let linear_thumbnail_item_id = auxiliary(source, &meta, LINEAR_URI)?;
    let delta_map_item_id = auxiliary(source, &meta, DELTA_URI)?;
    Ok(StyleReconstructionResources {
        metadata,
        linear_thumbnail_heif: standalone_auxiliary(
            source,
            &meta,
            linear_thumbnail_item_id,
            &source[hdlr.box_range()],
        )?,
        delta_map_heif: standalone_auxiliary(
            source,
            &meta,
            delta_map_item_id,
            &source[hdlr.box_range()],
        )?,
        metadata_item_id,
        linear_thumbnail_item_id,
        delta_map_item_id,
    })
}

fn auxc_uri_str(source: &[u8], range: std::ops::Range<usize>) -> Option<String> {
    let boxes = parse_boxes(source, range).ok()?;
    let property = boxes.first()?;
    let payload = source.get(property.data_start + 4..property.data_end)?;
    let end = payload
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(payload.len());
    Some(String::from_utf8_lossy(&payload[..end]).into_owned())
}

fn is_strippable_style_or_matte_uri(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    if lower.contains("hdrgainmap") || lower.contains("gainmap") {
        return false;
    }
    lower.contains("linearthumbnail")
        || lower.contains("styledeltamap")
        || lower.contains("portraiteffectsmatte")
        || lower.contains("semanticskinmatte")
        || lower.contains("semanticskymatte")
        || lower.contains("semantichairmatte")
        || lower.contains("semanticteethmatte")
        || lower.contains("semanticglassesmatte")
        || lower.contains("semanticpersonmatte")
        || lower.starts_with("tag:apple.com,2026:photo:aux:")
        || lower.starts_with("tag:apple.com,2023:photo:aux:")
}

/// Remove Photographic Styles, Texture Styles, Linear Thumbnail, StyleDeltaMap,
/// and Apple semantic matte auxiliary items from a still HEIC while preserving
/// the primary image, HDR Gain Map (`tmap` and/or Apple `hdrgainmap`), EXIF,
/// XMP, and original compressed HEVC item payloads verbatim.
pub fn strip_apple_styles_still_heif(source: &[u8]) -> Result<Vec<u8>> {
    let roots = parse_boxes(source, 0..source.len())?;
    let ftyp = roots
        .iter()
        .find(|b| b.kind == FourCC::new(*b"ftyp"))
        .ok_or_else(|| invalid("missing HEIF ftyp box"))?;
    let mut metas = roots.iter().filter(|b| b.kind == FourCC::new(*b"meta"));
    let root = metas
        .next()
        .ok_or_else(|| invalid("missing HEIF meta box"))?;
    if metas.next().is_some() {
        return Err(invalid("ambiguous HEIF meta box"));
    }
    let meta = parse_meta_box(source, root)?;
    let meta_children = parse_boxes(source, root.data_start + 4..root.data_end)?;
    let hdlr = meta_children
        .iter()
        .find(|b| b.kind == FourCC::new(*b"hdlr"))
        .ok_or_else(|| invalid("missing HEIF handler"))?;

    let mut dropped_roots = BTreeSet::new();
    for item in &meta.iinf.entries {
        if item.item_id == meta.primary_item_id {
            continue;
        }
        if item.item_type == Some(FourCC::new(*b"uri ")) {
            let raw = &source[item.box_range.clone()];
            if raw.windows(6).any(|w| w == b"styles" || w == b"Styles")
                || raw.windows(7).any(|w| w == b"texture")
                || raw.ends_with(STYLE_URI)
            {
                dropped_roots.insert(item.item_id);
                continue;
            }
        }
        let has_strippable_auxc = meta
            .ipma
            .entries
            .iter()
            .find(|e| e.item_id == item.item_id)
            .is_some_and(|entry| {
                entry.associations.iter().any(|assoc| {
                    meta.properties.iter().any(|prop| {
                        prop.index == u32::from(assoc.property_index)
                            && prop.kind == FourCC::new(*b"auxC")
                            && auxc_uri_str(source, prop.box_range.clone())
                                .as_deref()
                                .is_some_and(is_strippable_style_or_matte_uri)
                    })
                })
            });
        if has_strippable_auxc {
            dropped_roots.insert(item.item_id);
        }
    }

    // Collect all items reachable from non-dropped roots (primary, tmap, kept aux, exif, etc.)
    // while dropping any tiles owned exclusively by dropped roots.
    let mut dropped_all = BTreeSet::new();
    for &drop_id in &dropped_roots {
        dropped_all.extend(image_ids(&meta, drop_id));
    }
    let mut protected = image_ids(&meta, meta.primary_item_id);
    for item in &meta.iinf.entries {
        if !dropped_roots.contains(&item.item_id) && !dropped_all.contains(&item.item_id) {
            protected.extend(image_ids(&meta, item.item_id));
        }
    }
    let kept_ids: BTreeSet<u32> = meta
        .iinf
        .entries
        .iter()
        .map(|item| item.item_id)
        .filter(|id| protected.contains(id) && !dropped_roots.contains(id))
        .collect();

    let mut mdat = Vec::new();
    let mut locations = Vec::new();
    let mut infos = Vec::new();
    for item in &meta.iinf.entries {
        if !kept_ids.contains(&item.item_id) {
            continue;
        }
        infos.push(source[item.box_range.clone()].to_vec());
        if let Some(loc) = meta.iloc.entries.iter().find(|e| e.item_id == item.item_id) {
            let bytes = crate::validation::item_payload(source, meta.idat.as_ref(), loc)?;
            locations.push(IlocEntry {
                item_id: item.item_id,
                construction_method: 0,
                data_reference_index: 0,
                base_offset: 0,
                extents: vec![IlocExtent {
                    index: None,
                    offset: mdat.len() as u64,
                    length: bytes.len() as u64,
                }],
            });
            mdat.extend_from_slice(&bytes);
        }
    }

    let associations = meta
        .ipma
        .entries
        .iter()
        .filter(|e| kept_ids.contains(&e.item_id))
        .cloned()
        .collect::<Vec<_>>();
    let refs = meta
        .iref
        .as_ref()
        .map(|r| {
            r.entries
                .iter()
                .filter_map(|entry| {
                    if !kept_ids.contains(&entry.from_item_id) {
                        return None;
                    }
                    let targets = entry
                        .to_item_ids
                        .iter()
                        .copied()
                        .filter(|t| kept_ids.contains(t))
                        .collect::<Vec<_>>();
                    (!targets.is_empty()).then_some(xdremux_format::isobmff::IrefEntry {
                        kind: entry.kind,
                        from_item_id: entry.from_item_id,
                        to_item_ids: targets,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let props = meta
        .properties
        .iter()
        .flat_map(|p| source[p.box_range.clone()].iter().copied())
        .collect::<Vec<_>>();
    let mut iprp_body = make_box(FourCC::new(*b"ipco"), &props)?;
    iprp_body.extend(make_ipma_box(1, 1, &associations)?);
    let iprp = make_box(FourCC::new(*b"iprp"), &iprp_body)?;

    // Preserve any grpl (e.g., altr for tmap) whose entities are all kept.
    let grpl_bytes: Vec<u8> = meta_children
        .iter()
        .filter(|b| b.kind == FourCC::new(*b"grpl"))
        .flat_map(|b| source[b.box_range()].iter().copied())
        .collect();

    let iinf_version = if meta.iinf.entries.len() > u16::MAX as usize {
        1
    } else {
        0
    };
    let build_meta = |locs: &[IlocEntry]| -> Result<Vec<u8>> {
        let mut body = source[hdlr.box_range()].to_vec();
        body.extend(make_pitm_box(1, meta.primary_item_id)?);
        body.extend(make_iloc_box(2, 8, 8, 0, 0, locs)?);
        body.extend(make_iinf_box(iinf_version, &infos)?);
        body.extend(&iprp);
        if !refs.is_empty() {
            body.extend(make_iref_box(1, &refs)?);
        }
        body.extend(&grpl_bytes);
        Ok(make_full_box(FourCC::new(*b"meta"), 0, 0, &body)?)
    };
    let ftyp_bytes = &source[ftyp.box_range()];
    let offset = (ftyp_bytes.len() + build_meta(&locations)?.len() + 8) as u64;
    for entry in &mut locations {
        entry.extents[0].offset += offset;
    }
    let mut output = ftyp_bytes.to_vec();
    output.extend(build_meta(&locations)?);
    output.extend(make_box(FourCC::new(*b"mdat"), &mdat)?);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xdremux_format::isobmff::{IpmaAssociation, IpmaEntry, IrefEntry};
    fn fixture() -> Vec<u8> {
        fixture_with_auxiliaries(LINEAR_URI, DELTA_URI)
    }
    fn fixture_with_auxiliaries(first: &[u8], second: &[u8]) -> Vec<u8> {
        let cc = |s: &[u8; 4]| FourCC::new(*s);
        let mut metadata = 4u16.to_be_bytes().to_vec();
        metadata.extend([0, 0]);
        metadata.extend(b"uri \0");
        metadata.extend(STYLE_URI);
        let infos = vec![
            make_infe_box(1, cc(b"hvc1"), 0).unwrap(),
            make_infe_box(2, cc(b"hvc1"), 1).unwrap(),
            make_infe_box(3, cc(b"hvc1"), 1).unwrap(),
            make_full_box(cc(b"infe"), 2, 1, &metadata).unwrap(),
        ];
        let mut props = xdremux_format::isobmff::make_ispe_box(2, 2).unwrap();
        props.extend(make_full_box(cc(b"auxC"), 0, 0, first).unwrap());
        props.extend(make_full_box(cc(b"auxC"), 0, 0, second).unwrap());
        let entries = (1..=3)
            .map(|id| IpmaEntry {
                item_id: id,
                associations: if id == 1 {
                    vec![IpmaAssociation {
                        property_index: 1,
                        essential: true,
                    }]
                } else {
                    vec![
                        IpmaAssociation {
                            property_index: 1,
                            essential: true,
                        },
                        IpmaAssociation {
                            property_index: id as u16,
                            essential: true,
                        },
                    ]
                },
            })
            .collect::<Vec<_>>();
        let mut iprp = make_box(cc(b"ipco"), &props).unwrap();
        iprp.extend(make_ipma_box(0, 0, &entries).unwrap());
        let payloads = [
            b"SDR".as_slice(),
            b"Log".as_slice(),
            b"Delta".as_slice(),
            b"bplist00fake".as_slice(),
        ];
        let mut idat = Vec::new();
        let mut locations = Vec::new();
        for (n, p) in payloads.iter().enumerate() {
            locations.push(IlocEntry {
                item_id: n as u32 + 1,
                construction_method: 1,
                data_reference_index: 0,
                base_offset: 0,
                extents: vec![IlocExtent {
                    index: None,
                    offset: idat.len() as u64,
                    length: p.len() as u64,
                }],
            });
            idat.extend(*p);
        }
        let refs = vec![
            IrefEntry {
                kind: cc(b"auxl"),
                from_item_id: 2,
                to_item_ids: vec![1],
            },
            IrefEntry {
                kind: cc(b"auxl"),
                from_item_id: 3,
                to_item_ids: vec![1],
            },
            IrefEntry {
                kind: cc(b"cdsc"),
                from_item_id: 4,
                to_item_ids: vec![1],
            },
        ];
        let mut m =
            make_full_box(cc(b"hdlr"), 0, 0, b"\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        m.extend(make_pitm_box(0, 1).unwrap());
        m.extend(make_iinf_box(0, &infos).unwrap());
        m.extend(make_iloc_box(1, 4, 4, 0, 0, &locations).unwrap());
        m.extend(make_box(cc(b"iprp"), &iprp).unwrap());
        m.extend(make_iref_box(0, &refs).unwrap());
        m.extend(make_box(cc(b"idat"), &idat).unwrap());
        let mut result = make_box(cc(b"ftyp"), b"heic\0\0\0\0mif1heic").unwrap();
        result.extend(make_full_box(cc(b"meta"), 0, 0, &m).unwrap());
        result
    }
    #[test]
    fn extracts_closed_auxiliary_graphs_without_selecting_the_original_primary() {
        let source = fixture();
        let before = source.clone();
        let r = extract_style_reconstruction_resources(&source).unwrap();
        assert_eq!(r.metadata, b"bplist00fake");
        assert_eq!(source, before);
        for (data, expected, id) in [
            (&r.linear_thumbnail_heif, b"Log".as_slice(), 2),
            (&r.delta_map_heif, b"Delta".as_slice(), 3),
        ] {
            let boxes = parse_boxes(data, 0..data.len()).unwrap();
            let root = boxes
                .iter()
                .find(|b| b.kind == FourCC::new(*b"meta"))
                .unwrap();
            let m = parse_meta_box(data, root).unwrap();
            assert_eq!(m.primary_item_id, id);
            assert_eq!(m.iinf.entries.len(), 1);
            assert_eq!(
                crate::validation::item_payload(data, m.idat.as_ref(), &m.iloc.entries[0]).unwrap(),
                expected
            );
            assert!(m.ipma.entries[0]
                .associations
                .iter()
                .all(|a| a.property_index == 1));
        }
        assert!(!primary_image_signature(&source).unwrap().is_empty());
    }
    #[test]
    fn primary_signature_uses_the_container_boundary_before_an_opaque_tail() {
        let mut source = fixture();
        source.extend(make_box(FourCC::new(*b"mdat"), b"coded media").unwrap());
        let expected = primary_image_signature(&source).unwrap();
        source.extend_from_slice(b"\0\0\0\x01vendor opaque tail");
        assert_eq!(primary_image_signature(&source).unwrap(), expected);
        // A broken box before media is not an opaque tail.
        source[..4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(primary_image_signature(&source).is_err());
    }
    #[test]
    fn reconstruction_auxiliary_uri_rejects_prefixed_roles() {
        let mut prefixed_linear = b"vendor:".to_vec();
        prefixed_linear.extend(LINEAR_URI);
        let mut prefixed_delta = b"vendor:".to_vec();
        prefixed_delta.extend(DELTA_URI);
        let rejected = [
            fixture_with_auxiliaries(&prefixed_linear, DELTA_URI),
            fixture_with_auxiliaries(LINEAR_URI, &prefixed_delta),
        ]
        .map(|source| extract_style_reconstruction_resources(&source).is_err());
        assert_eq!(rejected, [true, true]);
    }
    #[test]
    fn reconstruction_auxiliary_uri_rejects_unterminated_roles() {
        let rejected = [
            fixture_with_auxiliaries(&LINEAR_URI[..LINEAR_URI.len() - 1], DELTA_URI),
            fixture_with_auxiliaries(LINEAR_URI, &DELTA_URI[..DELTA_URI.len() - 1]),
        ]
        .map(|source| extract_style_reconstruction_resources(&source).is_err());
        assert_eq!(rejected, [true, true]);
    }
    #[test]
    fn reconstruction_auxiliary_uri_accepts_subtype_bytes_after_terminator() {
        let mut linear_with_subtype = LINEAR_URI.to_vec();
        linear_with_subtype.extend([1, 2, 3]);
        let mut delta_with_subtype = DELTA_URI.to_vec();
        delta_with_subtype.extend([4, 5, 6]);
        for source in [
            fixture_with_auxiliaries(&linear_with_subtype, DELTA_URI),
            fixture_with_auxiliaries(LINEAR_URI, &delta_with_subtype),
        ] {
            let before = source.clone();
            let resources = extract_style_reconstruction_resources(&source).unwrap();
            assert_eq!(resources.linear_thumbnail_item_id, 2);
            assert_eq!(resources.delta_map_item_id, 3);
            assert_eq!(resources.metadata, b"bplist00fake");
            assert_eq!(source, before);
        }
    }
    #[test]
    fn unrelated_auxiliaries_are_not_person_or_skin_aliases() {
        let source = fixture_with_auxiliaries(
            b"urn:com:apple:photo:2019:aux:semanticskymatte\0",
            b"tag:apple.com,2026:photo:aux:semanticskinmatte\0",
        );
        let (skin, foreground) = extract_style_display_mattes(&source).unwrap();
        assert!(skin.is_none() && foreground.is_none());
        let source = fixture_with_auxiliaries(
            b"vendor:tag:apple.com,2026:photo:aux:semanticpersonmatte\0",
            b"vendor:urn:com:apple:photo:2019:aux:semanticskinmatte\0",
        );
        let (skin, foreground) = extract_style_display_mattes(&source).unwrap();
        assert!(skin.is_none() && foreground.is_none());
    }
    #[test]
    fn selects_linked_person_and_skin_without_crossing_roles() {
        let person = b"tag:apple.com,2026:photo:aux:semanticpersonmatte\0";
        let skin = b"urn:com:apple:photo:2019:aux:semanticskinmatte\0";
        let source = fixture_with_auxiliaries(person, skin);
        let (s, f) = extract_style_display_mattes(&source).unwrap();
        assert_eq!(s.unwrap().item_id, 3);
        assert_eq!(f.as_ref().unwrap().item_id, 2);
        assert!(!f.unwrap().foreground_proxy);
        let source = fixture_with_auxiliaries(
            b"urn:com:apple:photo:2018:aux:portraiteffectsmatte\0",
            person,
        );
        let (_, f) = extract_style_display_mattes(&source).unwrap();
        assert_eq!(f.unwrap().item_id, 3);
        let source = fixture_with_auxiliaries(person, person);
        assert!(extract_style_display_mattes(&source).is_err());
        let source =
            fixture_with_auxiliaries(b"urn:com:apple:photo:2018:aux:portraiteffectsmatte\0", skin);
        let (_, f) = extract_style_display_mattes(&source).unwrap();
        assert!(f.unwrap().foreground_proxy);
    }
    #[test]
    fn rejects_missing_links_and_truncated_resources() {
        let source = fixture();
        for n in [0, 4, 20, source.len() - 1] {
            assert!(extract_style_reconstruction_resources(&source[..n]).is_err());
        }
        let mut missing = source.clone();
        let at = missing.windows(4).position(|s| s == b"auxl").unwrap();
        missing[at..at + 4].copy_from_slice(b"junk");
        assert!(extract_style_reconstruction_resources(&missing).is_err());
        let mut changed = source;
        let at = changed.windows(3).position(|s| s == b"SDR").unwrap();
        changed[at] = b'X';
        assert_ne!(
            primary_image_signature(&changed).unwrap(),
            primary_image_signature(&fixture()).unwrap()
        );
    }
    #[test]
    fn strip_removes_styles_and_preserves_primary_image_signature() {
        let source = fixture();
        assert!(extract_style_reconstruction_resources(&source).is_ok());
        let stripped = strip_apple_styles_still_heif(&source).unwrap();
        assert!(extract_style_reconstruction_resources(&stripped).is_err());
        assert_eq!(
            primary_image_signature(&stripped).unwrap(),
            primary_image_signature(&source).unwrap()
        );
    }
}
