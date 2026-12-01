use xdremux_format::isobmff::{
    make_box, make_full_box, parse_boxes, parse_meta_box, scan_top_level_boxes, BoxHeader, ILOC,
    MDAT, META,
};

use crate::error::Result;
use crate::graph::{invalid, raw_box, rewrite_meta_and_relocate_iloc, DINF, DREF, HDLR, URL_};

fn make_dinf_box() -> Result<Vec<u8>> {
    // ISO-BMFF's self-contained data reference: one `url ` entry with flag 1.
    // This is the same minimal DataInformation graph used by the proven
    // ImageIO-compatible resource writer; it introduces no Apple product policy.
    let url = make_full_box(URL_, 0, 1, &[])?;
    let mut dref_payload = Vec::with_capacity(4 + url.len());
    dref_payload.extend_from_slice(&1_u32.to_be_bytes());
    dref_payload.extend_from_slice(&url);
    let dref = make_full_box(DREF, 0, 0, &dref_payload)?;
    Ok(make_box(DINF, &dref)?)
}

fn rebuild_meta_with_dinf(
    source: &[u8],
    meta_header: &BoxHeader,
    meta_children: &[BoxHeader],
    iloc: &[u8],
) -> Result<Vec<u8>> {
    let full_header_end = meta_header
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid("meta full-box header offset overflows"))?;
    let full_header = source
        .get(meta_header.data_start..full_header_end)
        .ok_or_else(|| invalid("meta full-box header is truncated"))?;

    let mut payload = full_header.to_vec();
    let mut saw_hdlr = false;
    let mut saw_iloc = false;
    for header in meta_children {
        if header.kind == ILOC {
            if saw_iloc {
                return Err(invalid("canonical HEIF meta contains more than one iloc"));
            }
            saw_iloc = true;
            payload.extend_from_slice(iloc);
        } else {
            payload.extend_from_slice(raw_box(source, header, "meta child")?);
        }
        if header.kind == HDLR {
            if saw_hdlr {
                return Err(invalid("canonical HEIF meta contains more than one hdlr"));
            }
            saw_hdlr = true;
            payload.extend_from_slice(&make_dinf_box()?);
        }
    }
    if !saw_hdlr {
        return Err(invalid(
            "canonical HEIF meta has no hdlr for DataInformation insertion",
        ));
    }
    if !saw_iloc {
        return Err(invalid("canonical HEIF meta has no iloc"));
    }
    make_box(META, &payload).map_err(|error| invalid(format!("canonical meta with dinf: {error}")))
}

pub(crate) fn ensure_canonical_data_information_box(source: &[u8]) -> Result<Vec<u8>> {
    let top = scan_top_level_boxes(source)?;
    let meta_header = top
        .boxes
        .iter()
        .find(|header| header.kind == META)
        .ok_or_else(|| invalid("canonical HEIF output has no meta box"))?;
    let mdat = top
        .boxes
        .iter()
        .find(|header| header.kind == MDAT)
        .ok_or_else(|| invalid("canonical HEIF output has no mdat box"))?;
    let meta = parse_meta_box(source, meta_header)?;
    let meta_children_start = meta_header
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid("meta child offset overflows"))?;
    let meta_children = parse_boxes(source, meta_children_start..meta_header.data_end)?;
    if meta_children.iter().any(|header| header.kind == DINF) {
        return Ok(source.to_vec());
    }
    let iloc_header = meta_children
        .iter()
        .find(|header| header.kind == ILOC)
        .ok_or_else(|| invalid("canonical HEIF output has no iloc box"))?;

    let output = rewrite_meta_and_relocate_iloc(
        source,
        &top,
        &meta,
        mdat,
        iloc_header,
        "DataInformation",
        |iloc| rebuild_meta_with_dinf(source, meta_header, &meta_children, iloc),
    )?;

    let reparsed_top = scan_top_level_boxes(&output)?;
    let reparsed_meta = reparsed_top
        .boxes
        .iter()
        .find(|header| header.kind == META)
        .ok_or_else(|| invalid("DataInformation rewrite lost meta box"))?;
    let children_start = reparsed_meta
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid("reparsed meta child offset overflows"))?;
    let children = parse_boxes(&output, children_start..reparsed_meta.data_end)?;
    if !children.iter().any(|header| header.kind == DINF) {
        return Err(invalid("DataInformation rewrite did not produce dinf"));
    }
    crate::validation::validate_gain_map_structure(&output)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dinf_contains_one_self_contained_url_reference() {
        let dinf = make_dinf_box().unwrap();
        let dinf_header = parse_boxes(&dinf, 0..dinf.len()).unwrap().remove(0);
        assert_eq!(dinf_header.kind, DINF);

        let dref_header = parse_boxes(&dinf, dinf_header.payload_range())
            .unwrap()
            .remove(0);
        assert_eq!(dref_header.kind, DREF);
        assert_eq!(
            &dinf[dref_header.data_start..dref_header.data_start + 4],
            &[0, 0, 0, 0]
        );
        assert_eq!(
            &dinf[dref_header.data_start + 4..dref_header.data_start + 8],
            &1_u32.to_be_bytes()
        );

        let url_start = dref_header.data_start + 8;
        let url_header = parse_boxes(&dinf, url_start..dref_header.data_end)
            .unwrap()
            .remove(0);
        assert_eq!(url_header.kind, URL_);
        assert_eq!(
            &dinf[url_header.data_start..url_header.data_end],
            &[0, 0, 0, 1]
        );
    }
}
