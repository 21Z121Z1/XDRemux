use xdremux_format::isobmff::{
    parse_boxes, parse_meta_box, scan_top_level_boxes, BoxHeader, IlocEntry, IpmaAssociation,
    ItemInfo, ParsedMeta, PropertyInfo, TopLevelScan, IINF, ILOC, IPRP, MDAT, META,
};
use xdremux_format::FourCC;

use crate::error::{HeifError, Result};

pub(crate) const HVC1: FourCC = FourCC::new(*b"hvc1");
pub(crate) const HVCC: FourCC = FourCC::new(*b"hvcC");
pub(crate) const GRID: FourCC = FourCC::new(*b"grid");
pub(crate) const MIME: FourCC = FourCC::new(*b"mime");
pub(crate) const EXIF: FourCC = FourCC::new(*b"Exif");
pub(crate) const TMAP: FourCC = FourCC::new(*b"tmap");
pub(crate) const URI: FourCC = FourCC::new(*b"uri ");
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
pub(crate) const PITM: FourCC = FourCC::new(*b"pitm");
pub(crate) const GRPL: FourCC = FourCC::new(*b"grpl");

pub(crate) fn invalid(message: impl Into<String>) -> HeifError {
    HeifError::invalid(message)
}

pub(crate) fn raw_box<'a>(data: &'a [u8], header: &BoxHeader, context: &str) -> Result<&'a [u8]> {
    data.get(header.box_range())
        .ok_or_else(|| invalid(format!("{context} box is outside input")))
}

pub(crate) fn raw_property<'a>(data: &'a [u8], property: &PropertyInfo) -> Result<&'a [u8]> {
    data.get(property.box_range.clone())
        .ok_or_else(|| invalid(format!("property {} is outside input", property.index)))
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
        .ok_or_else(|| invalid(format!("item {item_id} has no ipma entry")))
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
