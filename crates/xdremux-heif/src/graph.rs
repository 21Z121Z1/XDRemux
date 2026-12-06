use xdremux_format::isobmff::{
    make_box, make_iloc_box, parse_boxes, parse_meta_box, scan_top_level_boxes, BoxHeader,
    IlocEntry, IlocExtent, IpmaAssociation, ItemInfo, ParsedMeta, PropertyInfo, TopLevelScan, FTYP,
    IINF, ILOC, IPRP, MDAT, META,
};
use xdremux_format::FourCC;

use crate::error::{HeifError, Result};

pub(crate) const HVC1: FourCC = FourCC::new(*b"hvc1");
pub(crate) const HVCC: FourCC = FourCC::new(*b"hvcC");
pub(crate) const GRID: FourCC = FourCC::new(*b"grid");
pub(crate) const JPEG: FourCC = FourCC::new(*b"jpeg");
pub(crate) const MIME: FourCC = FourCC::new(*b"mime");
pub(crate) const EXIF: FourCC = FourCC::new(*b"Exif");
pub(crate) const TMAP: FourCC = FourCC::new(*b"tmap");
pub(crate) const URI: FourCC = FourCC::new(*b"uri ");
pub(crate) const IT35: FourCC = FourCC::new(*b"it35");
pub(crate) const AUXC: FourCC = FourCC::new(*b"auxC");
pub(crate) const AUXL: FourCC = FourCC::new(*b"auxl");
pub(crate) const CDSC: FourCC = FourCC::new(*b"cdsc");
pub(crate) const DIMG: FourCC = FourCC::new(*b"dimg");
pub(crate) const COLR: FourCC = FourCC::new(*b"colr");
pub(crate) const IROT: FourCC = FourCC::new(*b"irot");
pub(crate) const IMIR: FourCC = FourCC::new(*b"imir");
pub(crate) const CLAP: FourCC = FourCC::new(*b"clap");
pub(crate) const ISPE: FourCC = FourCC::new(*b"ispe");
pub(crate) const PIXI: FourCC = FourCC::new(*b"pixi");
pub(crate) const PREM: FourCC = FourCC::new(*b"prem");
pub(crate) const HDLR: FourCC = FourCC::new(*b"hdlr");
pub(crate) const DINF: FourCC = FourCC::new(*b"dinf");
pub(crate) const DREF: FourCC = FourCC::new(*b"dref");
pub(crate) const URL_: FourCC = FourCC::new(*b"url ");
pub(crate) const PITM: FourCC = FourCC::new(*b"pitm");
pub(crate) const GRPL: FourCC = FourCC::new(*b"grpl");
pub(crate) const ALTR: FourCC = FourCC::new(*b"altr");

pub(crate) fn invalid(message: impl Into<String>) -> HeifError {
    HeifError::invalid(message)
}

pub(crate) fn raw_box<'a>(data: &'a [u8], header: &BoxHeader, context: &str) -> Result<&'a [u8]> {
    data.get(header.box_range())
        .ok_or_else(|| invalid(format!("{context} box is outside source")))
}

pub(crate) fn raw_property<'a>(data: &'a [u8], property: &PropertyInfo) -> Result<&'a [u8]> {
    data.get(property.box_range.clone())
        .ok_or_else(|| invalid(format!("property {} is outside source", property.index)))
}

pub(crate) fn one_top_level<'a>(
    boxes: &'a [BoxHeader],
    kind: FourCC,
    context: &str,
) -> Result<&'a BoxHeader> {
    let mut matches = boxes.iter().filter(|header| header.kind == kind);
    let Some(first) = matches.next() else {
        return Err(invalid(format!("{context} is missing")));
    };
    if matches.next().is_some() {
        return Err(invalid(format!("{context} appears more than once")));
    }
    Ok(first)
}

pub(crate) fn child<'a>(
    children: &'a [BoxHeader],
    kind: FourCC,
    context: &str,
) -> Result<&'a BoxHeader> {
    children
        .iter()
        .find(|header| header.kind == kind)
        .ok_or_else(|| invalid(format!("{context}/{} is missing", kind)))
}

#[derive(Debug, Clone)]
pub(crate) struct Graph {
    pub(crate) top: TopLevelScan,
    pub(crate) meta_header: BoxHeader,
    pub(crate) meta_children: Vec<BoxHeader>,
    pub(crate) meta: ParsedMeta,
    pub(crate) mdat: BoxHeader,
}

pub(crate) fn parse_graph(data: &[u8], owner: &str) -> Result<Graph> {
    let top = scan_top_level_boxes(data)?;
    let meta_header = one_top_level(&top.boxes, META, &format!("{owner} meta"))?.clone();
    let mdat = one_top_level(&top.boxes, MDAT, &format!("{owner} mdat"))?.clone();
    let meta_children_start = meta_header
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid(format!("{owner} meta header offset overflows")))?;
    if meta_children_start > meta_header.data_end {
        return Err(invalid(format!(
            "{owner} meta full-box header is truncated"
        )));
    }
    let meta_children = parse_boxes(data, meta_children_start..meta_header.data_end)?;
    let meta = parse_meta_box(data, &meta_header)?;
    for kind in [IINF, ILOC, IPRP] {
        let _ = child(&meta_children, kind, owner)?;
    }
    Ok(Graph {
        top,
        meta_header,
        meta_children,
        meta,
        mdat,
    })
}

pub(crate) fn find_single_item(meta: &ParsedMeta, item_type: FourCC, context: &str) -> Result<u32> {
    let ids = meta
        .iinf
        .entries
        .iter()
        .filter(|item| item.item_type == Some(item_type))
        .map(|item| item.item_id)
        .collect::<Vec<_>>();
    match ids.as_slice() {
        [only] => Ok(*only),
        [] => Err(invalid(format!("{context} has no {item_type} item"))),
        _ => Err(invalid(format!("{context} has multiple {item_type} items"))),
    }
}

pub(crate) fn find_tmap(meta: &ParsedMeta, context: &str) -> Result<u32> {
    find_single_item(meta, TMAP, context)
}

pub(crate) fn item_info<'a>(
    meta: &'a ParsedMeta,
    item_id: u32,
    context: &str,
) -> Result<&'a ItemInfo> {
    meta.iinf
        .entries
        .iter()
        .find(|item| item.item_id == item_id)
        .ok_or_else(|| invalid(format!("{context} item {item_id} is missing")))
}

pub(crate) fn item_location<'a>(
    meta: &'a ParsedMeta,
    item_id: u32,
    context: &str,
) -> Result<&'a IlocEntry> {
    meta.iloc
        .entries
        .iter()
        .find(|entry| entry.item_id == item_id)
        .ok_or_else(|| invalid(format!("{context} item {item_id} has no iloc entry")))
}

pub(crate) fn item_payload(
    data: &[u8],
    graph: &Graph,
    item_id: u32,
    context: &str,
) -> Result<Vec<u8>> {
    let entry = item_location(&graph.meta, item_id, context)?;
    if entry.data_reference_index != 0 {
        return Err(invalid(format!(
            "{context} item {item_id} uses data_reference_index {}",
            entry.data_reference_index
        )));
    }
    let mut payload = Vec::new();
    for extent in &entry.extents {
        if extent.index.unwrap_or(0) != 0 {
            return Err(invalid(format!(
                "{context} item {item_id} uses a non-zero extent index"
            )));
        }
        let offset = entry.resolved_extent_offset(extent)?;
        let end = offset
            .checked_add(extent.length)
            .ok_or_else(|| invalid(format!("{context} item {item_id} extent overflows")))?;
        let range = match entry.construction_method {
            0 => {
                let start = u64::try_from(graph.mdat.data_start)
                    .map_err(|_| invalid(format!("{context} mdat offset exceeds u64")))?;
                let limit = u64::try_from(graph.mdat.data_end)
                    .map_err(|_| invalid(format!("{context} mdat end exceeds u64")))?;
                if offset < start || end > limit {
                    return Err(invalid(format!(
                        "{context} item {item_id} extent is outside mdat"
                    )));
                }
                let start = usize::try_from(offset).map_err(|_| {
                    invalid(format!("{context} item {item_id} offset exceeds usize"))
                })?;
                let end = usize::try_from(end)
                    .map_err(|_| invalid(format!("{context} item {item_id} end exceeds usize")))?;
                start..end
            }
            1 => {
                let idat = graph
                    .meta
                    .idat
                    .as_ref()
                    .ok_or_else(|| invalid(format!("{context} item {item_id} has no idat")))?;
                let idat_start = u64::try_from(idat.data_start)
                    .map_err(|_| invalid(format!("{context} idat offset exceeds u64")))?;
                let idat_length = u64::try_from(idat.data_end - idat.data_start)
                    .map_err(|_| invalid(format!("{context} idat length exceeds u64")))?;
                if end > idat_length {
                    return Err(invalid(format!(
                        "{context} item {item_id} idat extent is outside idat"
                    )));
                }
                let start = usize::try_from(idat_start.checked_add(offset).ok_or_else(|| {
                    invalid(format!("{context} item {item_id} idat offset overflows"))
                })?)
                .map_err(|_| invalid(format!("{context} item {item_id} offset exceeds usize")))?;
                let end = usize::try_from(idat_start.checked_add(end).ok_or_else(|| {
                    invalid(format!("{context} item {item_id} idat end overflows"))
                })?)
                .map_err(|_| invalid(format!("{context} item {item_id} end exceeds usize")))?;
                start..end
            }
            method => {
                return Err(invalid(format!(
                    "{context} item {item_id} uses unsupported construction_method {method}"
                )));
            }
        };
        payload.extend_from_slice(
            data.get(range).ok_or_else(|| {
                invalid(format!("{context} item {item_id} extent is outside input"))
            })?,
        );
    }
    if payload.is_empty() {
        return Err(invalid(format!(
            "{context} item {item_id} has an empty payload"
        )));
    }
    Ok(payload)
}

pub(crate) fn associated_properties(
    meta: &ParsedMeta,
    item_id: u32,
) -> Result<Vec<IpmaAssociation>> {
    meta.ipma
        .entries
        .iter()
        .find(|entry| entry.item_id == item_id)
        .map(|entry| entry.associations.clone())
        .ok_or_else(|| {
            invalid(format!(
                "semantic scaffold item {item_id} has no ipma entry"
            ))
        })
}

pub(crate) fn property_index_of_kind(meta: &ParsedMeta, item_id: u32, kind: FourCC) -> Option<u16> {
    meta.ipma
        .entries
        .iter()
        .find(|entry| entry.item_id == item_id)
        .and_then(|entry| {
            entry.associations.iter().find_map(|association| {
                meta.properties
                    .iter()
                    .find(|property| property.index == u32::from(association.property_index))
                    .filter(|property| property.kind == kind)
                    .map(|_| association.property_index)
            })
        })
}

pub(crate) fn ceil_div(value: u32, divisor: u32, context: &str) -> Result<u32> {
    value
        .checked_add(divisor - 1)
        .map(|sum| sum / divisor)
        .ok_or_else(|| invalid(format!("{context} geometry overflows")))
}

pub(crate) fn make_grid_payload(
    rows: u32,
    columns: u32,
    width: u32,
    height: u32,
    owner: &str,
) -> Result<Vec<u8>> {
    if !(1..=256).contains(&rows) || !(1..=256).contains(&columns) || width == 0 || height == 0 {
        return Err(invalid(format!("invalid {owner} grid geometry")));
    }
    let large = width > u32::from(u16::MAX) || height > u32::from(u16::MAX);
    let mut payload = vec![0, u8::from(large), (rows - 1) as u8, (columns - 1) as u8];
    if large {
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
    } else {
        payload.extend_from_slice(&(width as u16).to_be_bytes());
        payload.extend_from_slice(&(height as u16).to_be_bytes());
    }
    Ok(payload)
}

pub(crate) fn existing_idat_payload<'a>(source: &'a [u8], meta: &ParsedMeta) -> Result<&'a [u8]> {
    match meta.idat.as_ref() {
        Some(idat) => source
            .get(idat.payload_range())
            .ok_or_else(|| invalid("source idat payload is outside source")),
        None => Ok(&[]),
    }
}

pub(crate) fn normalized_existing_location(
    entry: &IlocEntry,
    placeholder: bool,
) -> Result<IlocEntry> {
    if entry.data_reference_index != 0 {
        return Err(invalid(format!(
            "item {} uses unsupported data_reference_index {}",
            entry.item_id, entry.data_reference_index
        )));
    }
    if !matches!(entry.construction_method, 0 | 1) {
        return Err(invalid(format!(
            "item {} uses unsupported construction_method {}",
            entry.item_id, entry.construction_method
        )));
    }
    let mut extents = Vec::with_capacity(entry.extents.len());
    for extent in &entry.extents {
        if extent.index.unwrap_or(0) != 0 {
            return Err(invalid(format!(
                "item {} uses unsupported non-zero extent_index",
                entry.item_id
            )));
        }
        extents.push(IlocExtent {
            index: None,
            offset: if placeholder && entry.construction_method == 0 {
                0
            } else {
                entry.resolved_extent_offset(extent)?
            },
            length: extent.length,
        });
    }
    Ok(IlocEntry {
        item_id: entry.item_id,
        construction_method: entry.construction_method,
        data_reference_index: 0,
        base_offset: 0,
        extents,
    })
}

pub(crate) fn ensure_u32(value: u64, context: &str, limit: &str) -> Result<()> {
    if value > u64::from(u32::MAX) {
        return Err(invalid(format!("{context} exceeds {limit}")));
    }
    Ok(())
}

pub(crate) fn append_property(
    output: &mut Vec<u8>,
    next_index: &mut u16,
    raw: &[u8],
    owner: &str,
) -> Result<u16> {
    if *next_index == 0 || *next_index > 0x7fff {
        return Err(invalid(format!("{owner} property index exceeds 15 bits")));
    }
    let index = *next_index;
    output.extend_from_slice(raw);
    *next_index = next_index
        .checked_add(1)
        .ok_or_else(|| invalid(format!("{owner} property index overflows")))?;
    Ok(index)
}

// Direct ProXDR and native HEIF have distinct historical brand-layout admission rules.
pub(crate) fn build_tmap_ftyp(source: &[u8], ftyp: &BoxHeader, strict: bool) -> Result<Vec<u8>> {
    let payload = source
        .get(ftyp.payload_range())
        .ok_or_else(|| invalid("ftyp payload is outside source"))?;
    if strict && (payload.len() < 8 || !(payload.len() - 8).is_multiple_of(4)) {
        return Err(invalid("ftyp payload has invalid brand layout"));
    }
    if payload.len() < 8 {
        return Err(invalid(
            "ftyp payload is shorter than major brand/minor version",
        ));
    }
    let mut output_payload = payload[..8].to_vec();
    let mut brands: Vec<[u8; 4]> =
        [*b"mif1", *b"tmap", *b"MiHE", *b"miaf", *b"MiHB", *b"heic"].to_vec();
    let (source_brands, _) = payload[8..].as_chunks::<4>();
    for brand in source_brands {
        if !brands.contains(brand) {
            brands.push(*brand);
        }
    }
    for brand in brands {
        output_payload.extend_from_slice(&brand);
    }
    Ok(make_box(FTYP, &output_payload)?)
}

fn shifted(value: u64, delta: i128, context: &str) -> Result<u64> {
    let shifted = i128::from(value)
        .checked_add(delta)
        .ok_or_else(|| invalid(format!("{context} overflows")))?;
    u64::try_from(shifted).map_err(|_| invalid(format!("{context} becomes negative or too large")))
}

fn relocated_iloc_entries(
    meta: &ParsedMeta,
    mdat: &BoxHeader,
    delta: i128,
    owner: &str,
) -> Result<Vec<IlocEntry>> {
    let mdat_start =
        u64::try_from(mdat.data_start).map_err(|_| invalid("mdat data offset exceeds u64"))?;
    let mdat_end =
        u64::try_from(mdat.data_end).map_err(|_| invalid("mdat end offset exceeds u64"))?;
    let mut entries = meta.iloc.entries.clone();
    for entry in &mut entries {
        if entry.construction_method != 0 {
            continue;
        }
        for extent in &mut entry.extents {
            let absolute = entry
                .base_offset
                .checked_add(extent.offset)
                .ok_or_else(|| {
                    invalid(format!("item {} extent offset overflows", entry.item_id))
                })?;
            let end = absolute
                .checked_add(extent.length)
                .ok_or_else(|| invalid(format!("item {} extent end overflows", entry.item_id)))?;
            if absolute < mdat_start || end > mdat_end {
                return Err(invalid(format!(
                    "item {} has file-backed data outside the primary mdat; {owner} canonicalization refuses to guess",
                    entry.item_id
                )));
            }
            extent.offset = shifted(extent.offset, delta, "iloc file-backed extent offset")?;
        }
    }
    Ok(entries)
}

pub(crate) fn rewrite_meta_and_relocate_iloc(
    source: &[u8],
    top: &TopLevelScan,
    meta: &ParsedMeta,
    mdat: &BoxHeader,
    iloc_header: &BoxHeader,
    owner: &str,
    mut build_meta: impl FnMut(&[u8]) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let original_iloc = raw_box(source, iloc_header, "iloc")?;
    let preliminary_meta = build_meta(original_iloc)?;

    let new_mdat_box_start = top
        .boxes
        .iter()
        .take_while(|header| header.box_start != mdat.box_start)
        .try_fold(0_usize, |offset, header| {
            let replacement_len = if header.kind == META {
                preliminary_meta.len()
            } else {
                header.size
            };
            offset
                .checked_add(replacement_len)
                .ok_or_else(|| invalid("canonical mdat file offset overflows"))
        })?;
    let mdat_header_size = mdat
        .data_start
        .checked_sub(mdat.box_start)
        .ok_or_else(|| invalid("mdat header geometry is invalid"))?;
    let new_mdat_data_start = new_mdat_box_start
        .checked_add(mdat_header_size)
        .ok_or_else(|| invalid("canonical mdat data offset overflows"))?;
    let delta = i128::try_from(new_mdat_data_start)
        .map_err(|_| invalid("new mdat data offset exceeds i128"))?
        - i128::try_from(mdat.data_start)
            .map_err(|_| invalid("old mdat data offset exceeds i128"))?;

    let relocated = relocated_iloc_entries(meta, mdat, delta, owner)?;
    let final_iloc = make_iloc_box(
        meta.iloc.version,
        meta.iloc.offset_size,
        meta.iloc.length_size,
        meta.iloc.base_offset_size,
        meta.iloc.index_size,
        &relocated,
    )
    .map_err(|error| invalid(format!("canonical relocated iloc: {error}")))?;
    let final_meta = build_meta(&final_iloc)?;
    if final_meta.len() != preliminary_meta.len() {
        let label = if owner == "consumer" {
            "canonical"
        } else {
            owner
        };
        return Err(invalid(format!(
            "{label} iloc rewrite changed meta size unexpectedly"
        )));
    }

    let trailing = source
        .get(top.trailing_range.clone())
        .ok_or_else(|| invalid("top-level trailing bytes are outside source"))?;
    let output_capacity = top.boxes.iter().try_fold(trailing.len(), |total, header| {
        total
            .checked_add(if header.kind == META {
                final_meta.len()
            } else {
                header.size
            })
            .ok_or_else(|| invalid("canonical HEIF output size overflows"))
    })?;
    let mut output = Vec::with_capacity(output_capacity);
    for header in &top.boxes {
        if header.kind == META {
            output.extend_from_slice(&final_meta);
        } else {
            output.extend_from_slice(raw_box(source, header, "top-level")?);
        }
    }
    output.extend_from_slice(trailing);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ftyp_retains_distinct_direct_and_native_admission_contracts() {
        for length in 8..=12 {
            let data = make_box(FTYP, &b"heic\0\0\0\0mif1"[..length]).unwrap();
            let boxes = parse_boxes(&data, 0..data.len()).unwrap();
            let ftyp = &boxes[0];
            let direct = build_tmap_ftyp(&data, ftyp, false).unwrap();
            if length == 8 || length == 12 {
                assert_eq!(build_tmap_ftyp(&data, ftyp, true).unwrap(), direct);
            } else {
                assert_eq!(
                    build_tmap_ftyp(&data, ftyp, true).unwrap_err().to_string(),
                    "invalid HEIF: ftyp payload has invalid brand layout"
                );
            }
        }
    }

    #[test]
    fn grid_and_property_errors_retain_original_owner() {
        for owner in ["native HEIF", "Photographic Styles"] {
            assert_eq!(
                make_grid_payload(0, 1, 8, 8, owner)
                    .unwrap_err()
                    .to_string(),
                format!("invalid HEIF: invalid {owner} grid geometry")
            );
            let mut bytes = vec![1, 2];
            let mut index = 0x8000;
            assert_eq!(
                append_property(&mut bytes, &mut index, &[3], owner)
                    .unwrap_err()
                    .to_string(),
                format!("invalid HEIF: {owner} property index exceeds 15 bits")
            );
            assert_eq!(bytes, [1, 2]);
            assert_eq!(index, 0x8000);
        }
    }
}
