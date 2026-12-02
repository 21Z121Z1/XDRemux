use std::collections::{BTreeMap, BTreeSet};

use xdremux_format::isobmff::{
    make_box, make_full_box, make_iinf_box, make_iloc_box, make_infe_box, make_ipma_box,
    make_iref_box, make_irot_box, make_ispe_box, parse_boxes, parse_meta_box, scan_top_level_boxes,
    BoxHeader, IlocEntry, IlocExtent, IpmaAssociation, IpmaEntry, IrefEntry, ItemInfo, ParsedMeta,
    PropertyInfo, FTYP, IDAT, IINF, ILOC, INFE, IPCO, IPMA, IPRP, IREF, MDAT, META,
};
use xdremux_format::{parse_hvcc_profile, ChromaSampling, Cursor, Endian, FourCC};
use xdremux_metadata::{HdrStaticMetadata, HdrTransfer};

use crate::direct::{DirectHevcGainMap, GainMapChannels};
use crate::error::{HeifError, Result};

const GRID: FourCC = FourCC::new(*b"grid");
const HVC1: FourCC = FourCC::new(*b"hvc1");
const HVCC: FourCC = FourCC::new(*b"hvcC");
const TMAP: FourCC = FourCC::new(*b"tmap");
const MIME: FourCC = FourCC::new(*b"mime");
const IT35: FourCC = FourCC::new(*b"it35");
const ISPE: FourCC = FourCC::new(*b"ispe");
const IROT: FourCC = FourCC::new(*b"irot");
const IMIR: FourCC = FourCC::new(*b"imir");
const COLR: FourCC = FourCC::new(*b"colr");
const PIXI: FourCC = FourCC::new(*b"pixi");
const AUXC: FourCC = FourCC::new(*b"auxC");
const DIMG: FourCC = FourCC::new(*b"dimg");
const AUXL: FourCC = FourCC::new(*b"auxl");
const CDSC: FourCC = FourCC::new(*b"cdsc");

const ISO_21496_AUX_TYPE: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const HDRGM_XMP_ITEM_NAME: &[u8] = b"hdrgm-xmp";
const GAIN_MAP_XMP_MARKERS: [&[u8]; 4] = [
    b"http://ns.adobe.com/hdr-gain-map/1.0/",
    b"hdrgm:",
    b"http://ns.apple.com/HDRGainMap/1.0/",
    b"HDRGainMap:",
];

/// Fully portable input to the native Rust HEIF assembler.
///
/// The caller owns HDR metadata semantics and codec work. This layer only owns
/// deterministic ISO-BMFF graph construction around a preserved compressed base.
#[derive(Debug, Clone, Copy)]
pub struct IsoGainMapAssembly<'a> {
    pub gain_map: DirectHevcGainMap<'a>,
    pub tmap_payload: &'a [u8],
    pub xmp_payload: &'a [u8],
    /// Source alternate-image ICC, when present. Otherwise the reconstructed
    /// image uses BT.2020 PQ; gain application primaries remain in tmap.
    pub alternate_icc: Option<&'a [u8]>,
    /// Explicit BT.2020 profile. None retains the existing consumer layout.
    pub profile: Option<HdrGainMapProfile>,
    /// Checked HDR metadata that describes the derived HDR image. Carriers are
    /// independent of the color profile: a compatible layout can still declare
    /// the source's mastering display and content light level.
    pub hdr_metadata: Option<HdrMetadataAssembly<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub struct HdrGainMapProfile {
    pub transfer: HdrTransfer,
}

/// HDR metadata carriers to write for the derived HDR image.
#[derive(Debug, Clone, Copy)]
pub struct HdrMetadataAssembly<'a> {
    pub static_metadata: &'a HdrStaticMetadata,
    pub registered_metadata: Option<&'a xdremux_metadata::RegisteredHdrMetadata>,
}

fn invalid(message: impl Into<String>) -> HeifError {
    HeifError::invalid(message)
}

fn raw_box<'a>(source: &'a [u8], header: &BoxHeader, context: &str) -> Result<&'a [u8]> {
    source
        .get(header.box_range())
        .ok_or_else(|| invalid(format!("{context} box is outside source")))
}

fn raw_property<'a>(source: &'a [u8], property: &PropertyInfo) -> Result<&'a [u8]> {
    source
        .get(property.box_range.clone())
        .ok_or_else(|| invalid(format!("property {} is outside source", property.index)))
}

fn one_top_level<'a>(boxes: &'a [BoxHeader], kind: FourCC, context: &str) -> Result<&'a BoxHeader> {
    let mut matches = boxes.iter().filter(|header| header.kind == kind);
    let Some(first) = matches.next() else {
        return Err(invalid(format!("{context} is missing")));
    };
    if matches.next().is_some() {
        return Err(invalid(format!("{context} appears more than once")));
    }
    Ok(first)
}

fn child<'a>(children: &'a [BoxHeader], kind: FourCC, context: &str) -> Result<&'a BoxHeader> {
    children
        .iter()
        .find(|header| header.kind == kind)
        .ok_or_else(|| invalid(format!("{context}/{} is missing", kind)))
}

struct RemovedGainMapGraph {
    ids: BTreeSet<u32>,
    replaced_tmap_id: Option<u32>,
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn mime_infe_item_name<'a>(source: &'a [u8], item: &ItemInfo) -> Result<Option<&'a [u8]>> {
    if item.item_type != Some(MIME) {
        return Ok(None);
    }
    let boxes = parse_boxes(source, item.box_range.clone())?;
    let [header] = boxes.as_slice() else {
        return Err(invalid(format!(
            "infe {} does not contain exactly one box",
            item.item_id
        )));
    };
    let mut cursor = Cursor::bounded(source, header.payload_range(), Endian::Big, "mime infe")?;
    let version = cursor.read_u8()?;
    cursor.skip(3)?;
    match version {
        2 => cursor.skip(2)?,
        3 => cursor.skip(4)?,
        _ => return Ok(None),
    }
    cursor.skip(6)?;
    Ok(Some(cursor.read_c_string()?))
}

fn is_gain_map_xmp_item(source: &[u8], meta: &ParsedMeta, item: &ItemInfo) -> Result<bool> {
    if item.item_type != Some(MIME) {
        return Ok(false);
    }
    if mime_infe_item_name(source, item)? == Some(HDRGM_XMP_ITEM_NAME) {
        return Ok(true);
    }
    let Some(location) = meta
        .iloc
        .entries
        .iter()
        .find(|entry| entry.item_id == item.item_id)
    else {
        return Ok(false);
    };
    let payload = crate::validation::item_payload(source, meta.idat.as_ref(), location)?;
    Ok(GAIN_MAP_XMP_MARKERS
        .iter()
        .any(|marker| contains_bytes(&payload, marker)))
}

fn canonical_gain_map_graph_ids(source: &[u8], meta: &ParsedMeta) -> Result<RemovedGainMapGraph> {
    let tmap_ids = meta
        .iinf
        .entries
        .iter()
        .filter(|item| item.item_type == Some(TMAP))
        .map(|item| item.item_id)
        .collect::<Vec<_>>();
    if tmap_ids.is_empty() {
        return Ok(RemovedGainMapGraph {
            ids: BTreeSet::new(),
            replaced_tmap_id: None,
        });
    }

    let Some(iref) = meta.iref.as_ref() else {
        return Err(invalid(
            "source contains tmap items without iref; canonical replacement refuses to guess",
        ));
    };
    let roots = tmap_ids
        .iter()
        .copied()
        .filter(|tmap_id| {
            iref.entries.iter().any(|reference| {
                reference.kind == DIMG
                    && reference.from_item_id == *tmap_id
                    && reference.to_item_ids.contains(&meta.primary_item_id)
            })
        })
        .collect::<Vec<_>>();
    let tmap_id = match roots.as_slice() {
        [only] => *only,
        [] => {
            return Err(invalid(
                "source contains tmap items but no canonical tmap -> primary dimg graph",
            ));
        }
        _ => {
            return Err(invalid(
                "source contains more than one canonical tmap -> primary graph",
            ));
        }
    };

    let mut removed = BTreeSet::from([tmap_id]);
    loop {
        let previous_len = removed.len();
        for reference in &iref.entries {
            if reference.kind == DIMG && removed.contains(&reference.from_item_id) {
                for target in &reference.to_item_ids {
                    if *target != meta.primary_item_id {
                        removed.insert(*target);
                    }
                }
            }
        }
        if removed.len() == previous_len {
            break;
        }
    }

    // Remove descriptive items that exclusively describe the replaced gain-map
    // graph (such as tmap-only it35 or gain-map-only HDRGainMap XMP), as well
    // as shared hdrgm/it35 descriptors that this replacement regenerates.
    // Shared photo descriptors (Exif, Photographic Styles/Texture uri items,
    // and non-gain-map XMP such as Face Regions) stay intact and have their
    // tmap target remapped in build_iref.
    let mut removed_cdsc = Vec::new();
    for item in &meta.iinf.entries {
        if item.item_id == meta.primary_item_id || removed.contains(&item.item_id) {
            continue;
        }
        let cdsc_targets: Vec<u32> = iref
            .entries
            .iter()
            .filter(|reference| reference.kind == CDSC && reference.from_item_id == item.item_id)
            .flat_map(|reference| reference.to_item_ids.iter().copied())
            .collect();
        if cdsc_targets.is_empty() || !cdsc_targets.iter().any(|target| removed.contains(target)) {
            continue;
        }
        let describes_only_removed = cdsc_targets.iter().all(|target| removed.contains(target))
            && !iref.entries.iter().any(|reference| {
                reference.kind != CDSC
                    && reference.from_item_id == item.item_id
                    && reference
                        .to_item_ids
                        .iter()
                        .any(|target| !removed.contains(target))
            });
        let replaces_derived_hdr_metadata = item.item_type == Some(IT35)
            || (item.item_type == Some(MIME) && is_gain_map_xmp_item(source, meta, item)?);
        if describes_only_removed || replaces_derived_hdr_metadata {
            removed_cdsc.push(item.item_id);
        }
    }
    removed.extend(removed_cdsc);
    if let Some((id, _)) =
        crate::hdr_metadata::read_unlinked_registered_metadata(source, meta, tmap_id)?
    {
        removed.insert(id);
    }
    removed.remove(&meta.primary_item_id);
    Ok(RemovedGainMapGraph {
        ids: removed,
        replaced_tmap_id: Some(tmap_id),
    })
}

fn ceil_div(value: u32, divisor: u32, context: &str) -> Result<u32> {
    value
        .checked_add(divisor - 1)
        .map(|sum| sum / divisor)
        .ok_or_else(|| invalid(format!("{context} geometry overflows")))
}

fn validate_assembly(spec: &IsoGainMapAssembly<'_>) -> Result<(u32, u32)> {
    if spec.tmap_payload.is_empty() {
        return Err(invalid(
            "native ISO Gain Map assembly requires a tmap payload",
        ));
    }
    if spec.xmp_payload.is_empty() {
        return Err(invalid(
            "native ISO Gain Map assembly requires an hdrgm XMP payload",
        ));
    }

    let gain = &spec.gain_map;
    if gain.gain_map_width == 0
        || gain.gain_map_height == 0
        || gain.tile_width == 0
        || gain.tile_height == 0
    {
        return Err(invalid("native ISO Gain Map has zero geometry"));
    }
    if !(8..=15).contains(&gain.profile.luma_bit_depth)
        || !(8..=15).contains(&gain.profile.chroma_bit_depth)
    {
        return Err(invalid(
            "native ISO Gain Map bit depth must fit the hvcC 8..15 range",
        ));
    }
    match (gain.profile.channels, gain.profile.chroma) {
        (GainMapChannels::Mono, ChromaSampling::Mono400) => {}
        (
            GainMapChannels::Rgb,
            ChromaSampling::Yuv420 | ChromaSampling::Yuv422 | ChromaSampling::Yuv444,
        ) => {}
        (GainMapChannels::Mono, _) => {
            return Err(invalid(
                "monochrome Gain Map semantics require 4:0:0 storage",
            ));
        }
        (GainMapChannels::Rgb, ChromaSampling::Mono400) => {
            return Err(invalid("RGB Gain Map semantics require color HEVC storage"));
        }
    }

    let columns = ceil_div(gain.gain_map_width, gain.tile_width, "gain-map columns")?;
    let rows = ceil_div(gain.gain_map_height, gain.tile_height, "gain-map rows")?;
    let expected_count = usize::try_from(
        rows.checked_mul(columns)
            .ok_or_else(|| invalid("native ISO Gain Map tile count overflows"))?,
    )
    .map_err(|_| invalid("native ISO Gain Map tile count exceeds usize"))?;
    if gain.tiles.len() != expected_count || gain.tiles.is_empty() {
        return Err(invalid(
            "native ISO Gain Map tile count does not match geometry",
        ));
    }

    for row in 0..rows {
        for column in 0..columns {
            let index = usize::try_from(row * columns + column)
                .map_err(|_| invalid("native ISO Gain Map tile index exceeds usize"))?;
            let tile = gain.tiles[index];
            if tile.payload.is_empty() {
                return Err(invalid("native ISO Gain Map contains an empty HEVC tile"));
            }
            let expected_width = gain
                .gain_map_width
                .checked_sub(
                    column
                        .checked_mul(gain.tile_width)
                        .ok_or_else(|| invalid("native ISO Gain Map tile x overflows"))?,
                )
                .ok_or_else(|| invalid("native ISO Gain Map tile x exceeds image"))?
                .min(gain.tile_width);
            let expected_height = gain
                .gain_map_height
                .checked_sub(
                    row.checked_mul(gain.tile_height)
                        .ok_or_else(|| invalid("native ISO Gain Map tile y overflows"))?,
                )
                .ok_or_else(|| invalid("native ISO Gain Map tile y exceeds image"))?
                .min(gain.tile_height);
            let logical_edge = tile.width == expected_width && tile.height == expected_height;
            let padded_full = tile.width == gain.tile_width && tile.height == gain.tile_height;
            if !logical_edge && !padded_full {
                return Err(invalid(
                    "native ISO Gain Map edge tile geometry is inconsistent",
                ));
            }
        }
    }

    let codec = parse_hvcc_profile(gain.hvcc)
        .map_err(|error| invalid(format!("invalid native Gain Map hvcC: {error}")))?;
    if codec.chroma_sampling != gain.profile.chroma
        || codec.luma_bit_depth != gain.profile.luma_bit_depth
        || codec.chroma_bit_depth != gain.profile.chroma_bit_depth
    {
        return Err(invalid(
            "native Gain Map hvcC does not match its encode profile",
        ));
    }

    Ok((rows, columns))
}

fn make_grid_payload(rows: u32, columns: u32, width: u32, height: u32) -> Result<Vec<u8>> {
    if !(1..=256).contains(&rows) || !(1..=256).contains(&columns) || width == 0 || height == 0 {
        return Err(invalid("invalid native HEIF grid geometry"));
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

fn make_auxc_box() -> Result<Vec<u8>> {
    Ok(make_full_box(AUXC, 0, 0, ISO_21496_AUX_TYPE)?)
}

fn make_nclx_box(primaries: u16, transfer: u16, matrix: u16) -> Result<Vec<u8>> {
    let mut payload = Vec::with_capacity(11);
    payload.extend_from_slice(b"nclx");
    payload.extend_from_slice(&primaries.to_be_bytes());
    payload.extend_from_slice(&transfer.to_be_bytes());
    payload.extend_from_slice(&matrix.to_be_bytes());
    payload.push(0x80);
    Ok(make_box(COLR, &payload)?)
}

fn make_gain_pixi_box(gain: &DirectHevcGainMap<'_>) -> Result<Vec<u8>> {
    let mut payload = vec![gain.profile.channels.semantic_channel_count()];
    match gain.profile.channels {
        GainMapChannels::Mono => payload.push(gain.profile.luma_bit_depth),
        GainMapChannels::Rgb => {
            payload.push(gain.profile.luma_bit_depth);
            payload.push(gain.profile.chroma_bit_depth);
            payload.push(gain.profile.chroma_bit_depth);
        }
    }
    Ok(make_full_box(PIXI, 0, 0, &payload)?)
}

fn make_tmap_pixi_box() -> Result<Vec<u8>> {
    Ok(make_full_box(PIXI, 0, 0, &[3, 10, 10, 10])?)
}

fn make_mime_infe_box(item_id: u32, flags: u32) -> Result<Vec<u8>> {
    let version = if item_id <= u32::from(u16::MAX) { 2 } else { 3 };
    let mut payload = Vec::new();
    if version == 2 {
        payload.extend_from_slice(&(item_id as u16).to_be_bytes());
    } else {
        payload.extend_from_slice(&item_id.to_be_bytes());
    }
    payload.extend_from_slice(&0u16.to_be_bytes());
    payload.extend_from_slice(MIME.as_bytes());
    payload.extend_from_slice(HDRGM_XMP_ITEM_NAME);
    payload.push(0);
    payload.extend_from_slice(b"application/rdf+xml\0");
    Ok(make_full_box(INFE, version, flags, &payload)?)
}

fn associated_property_index(meta: &ParsedMeta, item_id: u32, kind: FourCC) -> Option<u16> {
    let entry = meta
        .ipma
        .entries
        .iter()
        .find(|entry| entry.item_id == item_id)?;
    entry.associations.iter().find_map(|association| {
        meta.properties
            .iter()
            .find(|property| property.index == u32::from(association.property_index))
            .filter(|property| property.kind == kind)
            .map(|_| association.property_index)
    })
}

fn append_property(output: &mut Vec<u8>, next_index: &mut u16, raw: &[u8]) -> Result<u16> {
    if *next_index == 0 || *next_index > 0x7fff {
        return Err(invalid("native HEIF property index exceeds 15 bits"));
    }
    let index = *next_index;
    output.extend_from_slice(raw);
    *next_index = next_index
        .checked_add(1)
        .ok_or_else(|| invalid("native HEIF property index overflows"))?;
    Ok(index)
}

fn build_ftyp(source: &[u8], ftyp: &BoxHeader) -> Result<Vec<u8>> {
    let payload = source
        .get(ftyp.payload_range())
        .ok_or_else(|| invalid("ftyp payload is outside source"))?;
    if payload.len() < 8 || (payload.len() - 8) % 4 != 0 {
        return Err(invalid("ftyp payload has invalid brand layout"));
    }
    let mut output_payload = payload[..8].to_vec();
    let mut brands: Vec<[u8; 4]> =
        [*b"mif1", *b"tmap", *b"MiHE", *b"miaf", *b"MiHB", *b"heic"].to_vec();
    let (source_brands, remainder) = payload[8..].as_chunks::<4>();
    debug_assert!(remainder.is_empty());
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

/// Optional derived-image declarations written into the property container.
#[derive(Debug, Clone, Copy, Default)]
struct IprpOptions<'a> {
    alternate_icc: Option<&'a [u8]>,
    profile: Option<HdrGainMapProfile>,
    hdr_metadata: Option<HdrMetadataAssembly<'a>>,
}

fn build_iprp(
    source: &[u8],
    iprp_header: &BoxHeader,
    meta: &ParsedMeta,
    gain: &DirectHevcGainMap<'_>,
    graph: AssemblyGraph<'_>,
    options: IprpOptions<'_>,
) -> Result<Vec<u8>> {
    let IprpOptions {
        alternate_icc,
        profile,
        hdr_metadata,
    } = options;
    let mut properties = meta.properties.iter().collect::<Vec<_>>();
    properties.sort_by_key(|property| property.index);
    let mut ipco_payload = Vec::new();
    for (offset, property) in properties.iter().enumerate() {
        let expected = u32::try_from(offset + 1)
            .map_err(|_| invalid("native HEIF property count exceeds u32"))?;
        if property.index != expected {
            return Err(invalid("source ipco property indices are not contiguous"));
        }
        ipco_payload.extend_from_slice(raw_property(source, property)?);
    }
    let mut next_property_index = u16::try_from(properties.len() + 1)
        .map_err(|_| invalid("source ipco property count exceeds u16"))?;

    let geometry = crate::orientation::coded_geometry(source, meta)?;
    crate::orientation::require_coded_aspect(
        geometry.width,
        geometry.height,
        gain.gain_map_width,
        gain.gain_map_height,
        "Gain Map",
    )?;
    let primary_ispe = associated_property_index(meta, meta.primary_item_id, ISPE)
        .ok_or_else(|| invalid("primary item has no ispe property association"))?;
    let irot = match associated_property_index(meta, meta.primary_item_id, IROT) {
        Some(index) => index,
        None => append_property(
            &mut ipco_payload,
            &mut next_property_index,
            &make_irot_box(0)?,
        )?,
    };
    let (display_width, display_height) = crate::orientation::display_dimensions(
        geometry.width,
        geometry.height,
        geometry.quarter_turns_ccw,
    );
    let tmap_ispe = if profile.is_some()
        || (display_width, display_height) == (geometry.width, geometry.height)
    {
        primary_ispe
    } else {
        append_property(
            &mut ipco_payload,
            &mut next_property_index,
            &make_ispe_box(display_width, display_height)?,
        )?
    };
    // Apple and Samsung rotated photos declare the tone-map item at the
    // display size with irot 0. The gain map keeps the primary irot and the
    // coded pixel grid.
    let tmap_irot = if profile.is_some() || geometry.quarter_turns_ccw == 0 {
        irot
    } else {
        append_property(
            &mut ipco_payload,
            &mut next_property_index,
            &make_irot_box(0)?,
        )?
    };
    let imir = associated_property_index(meta, meta.primary_item_id, IMIR);
    let mirror_before_rotation = geometry.mirror_before_rotation
        || (profile.is_some()
            && imir.is_some()
            && associated_property_index(meta, meta.primary_item_id, IROT).is_none());
    let auxc = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        &make_auxc_box()?,
    )?;
    let gain_colr = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        // libheif's RGB tile encoder uses BT.601 YCbCr, full range. The
        // first two fields describe no colorimetry for gain-map values;
        // the matrix describes only their compression transform.
        &make_nclx_box(2, 2, 6)?,
    )?;
    let gain_pixi = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        &make_gain_pixi_box(gain)?,
    )?;
    let gain_ispe = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        &make_ispe_box(gain.gain_map_width, gain.gain_map_height)?,
    )?;
    let tile_hvcc = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        &make_box(HVCC, gain.hvcc)?,
    )?;
    let alternate_colr = if let Some(icc) = alternate_icc {
        let mut payload = b"prof".to_vec();
        payload.extend_from_slice(icc);
        make_box(COLR, &payload)?
    } else {
        make_nclx_box(9, profile.map_or(16, |p| p.transfer.cicp()), 9)?
    };
    let tmap_colr = append_property(&mut ipco_payload, &mut next_property_index, &alternate_colr)?;
    let tmap_pixi = append_property(
        &mut ipco_payload,
        &mut next_property_index,
        &make_tmap_pixi_box()?,
    )?;
    let mut hdr_static_properties = Vec::new();
    if let Some(metadata) = hdr_metadata {
        metadata
            .static_metadata
            .validate()
            .map_err(|e| invalid(e.to_string()))?;
        if let Some(mastering) = &metadata.static_metadata.mastering_display {
            let payload = mastering
                .to_mdcv_payload()
                .map_err(|e| invalid(e.to_string()))?;
            hdr_static_properties.push(append_property(
                &mut ipco_payload,
                &mut next_property_index,
                &make_box(FourCC::new(*b"mdcv"), &payload)?,
            )?);
        }
        if let Some(light) = metadata.static_metadata.content_light_level {
            let payload = light
                .to_clli_payload()
                .map_err(|e| invalid(e.to_string()))?;
            hdr_static_properties.push(append_property(
                &mut ipco_payload,
                &mut next_property_index,
                &make_box(FourCC::new(*b"clli"), &payload)?,
            )?);
        }
    }

    let mut tile_ispe_by_size = BTreeMap::new();
    for tile in gain.tiles {
        let size = (tile.width, tile.height);
        if let std::collections::btree_map::Entry::Vacant(entry) = tile_ispe_by_size.entry(size) {
            let index = append_property(
                &mut ipco_payload,
                &mut next_property_index,
                &make_ispe_box(tile.width, tile.height)?,
            )?;
            entry.insert(index);
        }
    }

    let ipco_part = make_box(IPCO, &ipco_payload)?;
    let last_property_index = next_property_index.saturating_sub(1);
    let mut ipma_entries = meta
        .ipma
        .entries
        .iter()
        .filter(|entry| !graph.removed.contains(&entry.item_id))
        .cloned()
        .collect::<Vec<_>>();
    if profile.is_some() && associated_property_index(meta, meta.primary_item_id, IROT).is_none() {
        let primary = ipma_entries
            .iter_mut()
            .find(|entry| entry.item_id == meta.primary_item_id)
            .ok_or_else(|| invalid("primary item has no property associations"))?;
        primary.associations.push(IpmaAssociation {
            property_index: irot,
            essential: true,
        });
    }
    if profile.is_some() && associated_property_index(meta, meta.primary_item_id, COLR).is_none() {
        let color_indices = crate::validation::primary_color_property_indices(meta)?;
        let primary = ipma_entries
            .iter_mut()
            .find(|e| e.item_id == meta.primary_item_id)
            .ok_or_else(|| invalid("primary image has no property associations"))?;
        for property_index in color_indices {
            primary.associations.push(IpmaAssociation {
                property_index,
                essential: true,
            });
        }
    }
    if profile.is_some() {
        let base_items = crate::validation::primary_image_items(meta)?;
        for entry in ipma_entries
            .iter_mut()
            .filter(|e| base_items.contains(&e.item_id))
        {
            for association in &mut entry.associations {
                if meta.properties.iter().any(|p| {
                    p.index == u32::from(association.property_index)
                        && matches!(p.kind.as_bytes(), b"colr" | b"hvcC" | b"irot")
                }) {
                    association.essential = true;
                }
            }
        }
    }
    for (tile_id, tile) in graph
        .ids
        .tile_ids
        .iter()
        .copied()
        .zip(gain.tiles.iter().copied())
    {
        let tile_ispe = *tile_ispe_by_size
            .get(&(tile.width, tile.height))
            .ok_or_else(|| invalid("native HEIF tile ispe mapping is missing"))?;
        ipma_entries.push(IpmaEntry {
            item_id: tile_id,
            associations: vec![
                IpmaAssociation {
                    property_index: tile_ispe,
                    essential: true,
                },
                IpmaAssociation {
                    property_index: gain_colr,
                    essential: true,
                },
                IpmaAssociation {
                    property_index: tile_hvcc,
                    essential: true,
                },
            ],
        });
    }
    ipma_entries.push(IpmaEntry {
        item_id: graph.ids.gain_id,
        associations: vec![
            IpmaAssociation {
                property_index: gain_colr,
                essential: true,
            },
            IpmaAssociation {
                property_index: gain_ispe,
                essential: false,
            },
            IpmaAssociation {
                property_index: gain_pixi,
                essential: false,
            },
            IpmaAssociation {
                property_index: irot,
                essential: true,
            },
            IpmaAssociation {
                property_index: auxc,
                essential: true,
            },
        ],
    });
    if let Some(imir) = imir {
        let associations = &mut ipma_entries
            .last_mut()
            .expect("gain-map ipma entry was just pushed")
            .associations;
        let position = if mirror_before_rotation {
            associations
                .iter()
                .position(|association| association.property_index == irot)
                .expect("primary irot association was just added")
        } else {
            associations.len()
        };
        associations.insert(
            position,
            IpmaAssociation {
                property_index: imir,
                essential: true,
            },
        );
    }
    ipma_entries.push(IpmaEntry {
        item_id: graph.ids.tmap_id,
        associations: vec![
            IpmaAssociation {
                property_index: tmap_colr,
                essential: true,
            },
            IpmaAssociation {
                property_index: tmap_ispe,
                essential: false,
            },
            IpmaAssociation {
                property_index: tmap_pixi,
                essential: false,
            },
            IpmaAssociation {
                property_index: tmap_irot,
                essential: true,
            },
        ],
    });
    let tmap_associations = &mut ipma_entries.last_mut().unwrap().associations;
    if profile.is_some() {
        if let Some(imir) = imir {
            let position = if mirror_before_rotation {
                3
            } else {
                tmap_associations.len()
            };
            tmap_associations.insert(
                position,
                IpmaAssociation {
                    property_index: imir,
                    essential: true,
                },
            );
        }
    }
    for property_index in hdr_static_properties {
        tmap_associations.push(IpmaAssociation {
            property_index,
            essential: false,
        });
    }

    let maximum_item_id = ipma_entries
        .iter()
        .map(|entry| entry.item_id)
        .max()
        .unwrap_or(0);
    let ipma_version = if maximum_item_id > u32::from(u16::MAX) {
        1
    } else {
        meta.ipma.version
    };
    let ipma_flags = if last_property_index > 0x7f {
        meta.ipma.flags | 1
    } else {
        meta.ipma.flags
    };
    let ipma_part = make_ipma_box(ipma_version, ipma_flags, &ipma_entries)?;

    let iprp_children = parse_boxes(source, iprp_header.payload_range())?;
    let mut payload = Vec::new();
    let mut saw_ipco = false;
    let mut saw_ipma = false;
    for header in &iprp_children {
        if header.kind == IPCO {
            if saw_ipco {
                return Err(invalid("source iprp contains more than one ipco"));
            }
            saw_ipco = true;
            payload.extend_from_slice(&ipco_part);
        } else if header.kind == IPMA {
            if saw_ipma {
                return Err(invalid("source iprp contains more than one ipma"));
            }
            saw_ipma = true;
            payload.extend_from_slice(&ipma_part);
        } else {
            payload.extend_from_slice(raw_box(source, header, "iprp child")?);
        }
    }
    if !saw_ipco || !saw_ipma {
        return Err(invalid("source iprp is missing ipco/ipma"));
    }
    Ok(make_box(IPRP, &payload)?)
}

fn build_iinf(source: &[u8], meta: &ParsedMeta, graph: AssemblyGraph<'_>) -> Result<Vec<u8>> {
    let AssemblyItemIds {
        tile_ids,
        gain_id,
        tmap_id,
        xmp_id,
        extension_id,
    } = graph.ids;
    let mut entries = Vec::new();
    for item in &meta.iinf.entries {
        if graph.removed.contains(&item.item_id) {
            continue;
        }
        entries.push(
            source
                .get(item.box_range.clone())
                .ok_or_else(|| invalid(format!("infe {} is outside source", item.item_id)))?
                .to_vec(),
        );
    }
    for tile_id in tile_ids {
        entries.push(make_infe_box(*tile_id, HVC1, 1)?);
    }
    entries.push(make_infe_box(gain_id, GRID, 1)?);
    entries.push(make_infe_box(tmap_id, TMAP, 0)?);
    entries.push(make_mime_infe_box(xmp_id, 1)?);
    if let Some(id) = extension_id {
        entries.push(make_infe_box(id, IT35, 1)?);
    }

    let version = if meta.iinf.version == 0 && entries.len() > usize::from(u16::MAX) {
        1
    } else {
        meta.iinf.version
    };
    Ok(make_iinf_box(version, &entries)?)
}

fn build_iref(meta: &ParsedMeta, graph: AssemblyGraph<'_>) -> Result<Vec<u8>> {
    let AssemblyItemIds {
        tile_ids,
        gain_id,
        tmap_id,
        xmp_id,
        extension_id,
    } = graph.ids;
    let removed = graph.removed;
    let mut entries = meta.iref.as_ref().map_or_else(Vec::new, |iref| {
        iref.entries
            .iter()
            .filter_map(|reference| {
                if removed.contains(&reference.from_item_id) {
                    return None;
                }
                let remap_tmap = matches!(reference.kind, CDSC | AUXL);
                let mut to_item_ids = Vec::with_capacity(reference.to_item_ids.len());
                for &item_id in &reference.to_item_ids {
                    if remap_tmap && graph.replaced_tmap_id == Some(item_id) {
                        if !to_item_ids.contains(&tmap_id) {
                            to_item_ids.push(tmap_id);
                        }
                    } else if !removed.contains(&item_id) {
                        to_item_ids.push(item_id);
                    }
                }
                if to_item_ids.is_empty() {
                    None
                } else {
                    Some(IrefEntry {
                        kind: reference.kind,
                        from_item_id: reference.from_item_id,
                        to_item_ids,
                    })
                }
            })
            .collect()
    });
    entries.push(IrefEntry {
        kind: DIMG,
        from_item_id: gain_id,
        to_item_ids: tile_ids.to_vec(),
    });
    entries.push(IrefEntry {
        kind: DIMG,
        from_item_id: tmap_id,
        to_item_ids: vec![meta.primary_item_id, gain_id],
    });
    entries.push(IrefEntry {
        kind: AUXL,
        from_item_id: gain_id,
        to_item_ids: vec![meta.primary_item_id, tmap_id],
    });
    entries.push(IrefEntry {
        kind: CDSC,
        from_item_id: xmp_id,
        to_item_ids: vec![meta.primary_item_id, tmap_id],
    });
    if let Some(id) = extension_id {
        entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: id,
            to_item_ids: vec![tmap_id],
        });
    }

    let maximum_item_id = entries
        .iter()
        .flat_map(|entry| {
            std::iter::once(entry.from_item_id).chain(entry.to_item_ids.iter().copied())
        })
        .max()
        .unwrap_or(0);
    let source_version = meta.iref.as_ref().map_or(0, |iref| iref.version);
    let version = if maximum_item_id > u32::from(u16::MAX) {
        1
    } else {
        source_version
    };
    Ok(make_iref_box(version, &entries)?)
}

fn existing_idat_payload<'a>(source: &'a [u8], meta: &ParsedMeta) -> Result<&'a [u8]> {
    match meta.idat.as_ref() {
        Some(idat) => source
            .get(idat.payload_range())
            .ok_or_else(|| invalid("source idat payload is outside source")),
        None => Ok(&[]),
    }
}

fn normalized_existing_location(entry: &IlocEntry, placeholder: bool) -> Result<IlocEntry> {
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
        let offset = if placeholder && entry.construction_method == 0 {
            0
        } else {
            entry.resolved_extent_offset(extent)?
        };
        extents.push(IlocExtent {
            index: None,
            offset,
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

fn ensure_u32(value: u64, context: &str) -> Result<()> {
    if value > u64::from(u32::MAX) {
        return Err(invalid(format!(
            "{context} exceeds the current 32-bit iloc contract"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct AssemblyItemIds<'a> {
    tile_ids: &'a [u32],
    gain_id: u32,
    tmap_id: u32,
    xmp_id: u32,
    extension_id: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
struct AssemblyGraph<'a> {
    ids: AssemblyItemIds<'a>,
    removed: &'a BTreeSet<u32>,
    replaced_tmap_id: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
struct AppendedIdatLayout {
    gain_grid_offset: u64,
    gain_grid_length: u64,
    tmap_offset: u64,
    tmap_length: u64,
    xmp_offset: u64,
    xmp_length: u64,
    extension: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Copy)]
struct MdatRelocation {
    new_data_start: u64,
    original_payload_len: usize,
}

fn build_placeholder_locations(
    meta: &ParsedMeta,
    ids: AssemblyItemIds<'_>,
    layout: AppendedIdatLayout,
    gain: &DirectHevcGainMap<'_>,
    removed: &BTreeSet<u32>,
) -> Result<Vec<IlocEntry>> {
    let mut entries = meta
        .iloc
        .entries
        .iter()
        .filter(|entry| !removed.contains(&entry.item_id))
        .map(|entry| normalized_existing_location(entry, true))
        .collect::<Result<Vec<_>>>()?;
    for (tile_id, tile) in ids.tile_ids.iter().copied().zip(gain.tiles.iter().copied()) {
        entries.push(IlocEntry {
            item_id: tile_id,
            construction_method: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset: 0,
                length: u64::try_from(tile.payload.len())
                    .map_err(|_| invalid("HEVC tile length exceeds u64"))?,
            }],
        });
    }
    for (item_id, offset, length) in [
        (
            ids.gain_id,
            layout.gain_grid_offset,
            layout.gain_grid_length,
        ),
        (ids.tmap_id, layout.tmap_offset, layout.tmap_length),
        (ids.xmp_id, layout.xmp_offset, layout.xmp_length),
    ]
    .into_iter()
    .chain(
        ids.extension_id
            .zip(layout.extension)
            .map(|(id, (offset, length))| (id, offset, length)),
    ) {
        entries.push(IlocEntry {
            item_id,
            construction_method: 1,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset,
                length,
            }],
        });
    }
    entries.sort_by_key(|entry| entry.item_id);
    Ok(entries)
}

fn build_final_locations(
    source: &[u8],
    meta: &ParsedMeta,
    mdat: &BoxHeader,
    relocation: MdatRelocation,
    graph: AssemblyGraph<'_>,
    layout: AppendedIdatLayout,
    gain: &DirectHevcGainMap<'_>,
) -> Result<Vec<IlocEntry>> {
    let old_mdat_start =
        u64::try_from(mdat.data_start).map_err(|_| invalid("source mdat offset exceeds u64"))?;
    let old_mdat_end =
        u64::try_from(mdat.data_end).map_err(|_| invalid("source mdat end exceeds u64"))?;
    let idat_len = u64::try_from(existing_idat_payload(source, meta)?.len())
        .map_err(|_| invalid("source idat length exceeds u64"))?;

    let mut entries = Vec::new();
    for entry in &meta.iloc.entries {
        if graph.removed.contains(&entry.item_id) {
            continue;
        }
        let mut normalized = normalized_existing_location(entry, false)?;
        for extent in &mut normalized.extents {
            if normalized.construction_method == 0 {
                let old_start = extent.offset;
                let old_end = old_start.checked_add(extent.length).ok_or_else(|| {
                    invalid(format!("item {} extent end overflows", entry.item_id))
                })?;
                if old_start < old_mdat_start || old_end > old_mdat_end {
                    return Err(invalid(format!(
                        "item {} has file-backed data outside the primary mdat; native augmentation refuses to guess",
                        entry.item_id
                    )));
                }
                let relative = old_start - old_mdat_start;
                extent.offset =
                    relocation
                        .new_data_start
                        .checked_add(relative)
                        .ok_or_else(|| {
                            invalid(format!("item {} relocated offset overflows", entry.item_id))
                        })?;
            } else {
                let end = extent.offset.checked_add(extent.length).ok_or_else(|| {
                    invalid(format!("item {} idat extent end overflows", entry.item_id))
                })?;
                if end > idat_len {
                    return Err(invalid(format!(
                        "item {} has an idat extent outside the preserved source idat",
                        entry.item_id
                    )));
                }
            }
            ensure_u32(extent.offset, "existing iloc offset")?;
            ensure_u32(extent.length, "existing iloc length")?;
        }
        entries.push(normalized);
    }

    let mut appended = 0u64;
    let original_payload_len = u64::try_from(relocation.original_payload_len)
        .map_err(|_| invalid("source mdat payload length exceeds u64"))?;
    for (tile_id, tile) in graph
        .ids
        .tile_ids
        .iter()
        .copied()
        .zip(gain.tiles.iter().copied())
    {
        let offset = relocation
            .new_data_start
            .checked_add(original_payload_len)
            .and_then(|value| value.checked_add(appended))
            .ok_or_else(|| invalid("native HEVC tile file offset overflows"))?;
        let length = u64::try_from(tile.payload.len())
            .map_err(|_| invalid("native HEVC tile length exceeds u64"))?;
        ensure_u32(offset, "native HEVC tile offset")?;
        ensure_u32(length, "native HEVC tile length")?;
        entries.push(IlocEntry {
            item_id: tile_id,
            construction_method: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset,
                length,
            }],
        });
        appended = appended
            .checked_add(length)
            .ok_or_else(|| invalid("native HEVC tile payload length overflows"))?;
    }

    for (item_id, offset, length) in [
        (
            graph.ids.gain_id,
            layout.gain_grid_offset,
            layout.gain_grid_length,
        ),
        (graph.ids.tmap_id, layout.tmap_offset, layout.tmap_length),
        (graph.ids.xmp_id, layout.xmp_offset, layout.xmp_length),
    ]
    .into_iter()
    .chain(
        graph
            .ids
            .extension_id
            .zip(layout.extension)
            .map(|(id, (offset, length))| (id, offset, length)),
    ) {
        ensure_u32(offset, "native idat offset")?;
        ensure_u32(length, "native idat length")?;
        entries.push(IlocEntry {
            item_id,
            construction_method: 1,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![IlocExtent {
                index: None,
                offset,
                length,
            }],
        });
    }
    entries.sort_by_key(|entry| entry.item_id);
    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn build_meta(
    source: &[u8],
    meta_header: &BoxHeader,
    meta_children: &[BoxHeader],
    iinf: &[u8],
    iloc: &[u8],
    iprp: &[u8],
    iref: &[u8],
    idat: &[u8],
) -> Result<Vec<u8>> {
    let full_header_end = meta_header
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid("meta full-box header offset overflows"))?;
    let full_header = source
        .get(meta_header.data_start..full_header_end)
        .ok_or_else(|| invalid("meta full-box header is truncated"))?;
    let mut payload = full_header.to_vec();
    let mut saw_iref = false;
    let mut saw_idat = false;
    for header in meta_children {
        if header.kind == IINF {
            payload.extend_from_slice(iinf);
        } else if header.kind == ILOC {
            payload.extend_from_slice(iloc);
        } else if header.kind == IPRP {
            payload.extend_from_slice(iprp);
        } else if header.kind == IREF {
            if saw_iref {
                return Err(invalid("source meta contains more than one iref"));
            }
            saw_iref = true;
            payload.extend_from_slice(iref);
        } else if header.kind == IDAT {
            if saw_idat {
                return Err(invalid("source meta contains more than one idat"));
            }
            saw_idat = true;
            payload.extend_from_slice(idat);
        } else {
            payload.extend_from_slice(raw_box(source, header, "meta child")?);
        }
    }
    if !saw_iref {
        payload.extend_from_slice(iref);
    }
    if !saw_idat {
        payload.extend_from_slice(idat);
    }
    Ok(make_box(META, &payload)?)
}

/// Construct an ISO 21496 tiled HEVC Gain Map graph directly from an ordinary
/// source HEIF. No external language implementation, ImageIO, or temporary JPEG Gain Map graph is
/// required. The compressed base item data is preserved byte-for-byte.
pub fn assemble_iso_gain_map_heif(
    source: &[u8],
    assembly: &IsoGainMapAssembly<'_>,
) -> Result<Vec<u8>> {
    if assembly.profile.is_some() && assembly.alternate_icc.is_some() {
        return Err(invalid("explicit BT.2020 profiles cannot override the derived color encoding with an alternate ICC"));
    }
    let (rows, columns) = validate_assembly(assembly)?;
    let gain = &assembly.gain_map;

    let top = scan_top_level_boxes(source)?;
    let ftyp = one_top_level(&top.boxes, FTYP, "ftyp")?;
    let meta_header = one_top_level(&top.boxes, META, "meta")?;
    let mdat = one_top_level(&top.boxes, MDAT, "mdat")?;
    let meta = parse_meta_box(source, meta_header)?;
    let removed_graph = canonical_gain_map_graph_ids(source, &meta)?;
    let removed_graph_ids = &removed_graph.ids;
    let meta_children_start = meta_header
        .data_start
        .checked_add(4)
        .ok_or_else(|| invalid("meta child offset overflows"))?;
    if meta_children_start > meta_header.data_end {
        return Err(invalid("meta full-box header is truncated"));
    }
    let meta_children = parse_boxes(source, meta_children_start..meta_header.data_end)?;
    let iprp_header = child(&meta_children, IPRP, "meta")?;
    let _ = child(&meta_children, IINF, "meta")?;
    let _ = child(&meta_children, ILOC, "meta")?;

    let original_max_item_id = meta
        .iinf
        .entries
        .iter()
        .filter(|item| !removed_graph_ids.contains(&item.item_id))
        .map(|item| item.item_id)
        .max()
        .ok_or_else(|| invalid("source HEIF has no items"))?;
    let mut next_item_id = original_max_item_id
        .checked_add(1)
        .ok_or_else(|| invalid("native HEIF item ID overflows"))?;
    let mut allocate = || -> Result<u32> {
        let value = next_item_id;
        next_item_id = next_item_id
            .checked_add(1)
            .ok_or_else(|| invalid("native HEIF item ID overflows"))?;
        Ok(value)
    };

    let mut tile_ids = Vec::with_capacity(gain.tiles.len());
    for _ in gain.tiles {
        tile_ids.push(allocate()?);
    }
    let gain_id = allocate()?;
    let tmap_id = allocate()?;
    let xmp_id = allocate()?;
    let extension_payload = assembly
        .hdr_metadata
        .and_then(|m| m.registered_metadata)
        .map(|m| m.to_it35_payload().map_err(|e| invalid(e.to_string())))
        .transpose()?;
    let extension_id = if extension_payload.is_some() {
        Some(allocate()?)
    } else {
        None
    };
    let maximum_item_id = extension_id.unwrap_or(xmp_id);
    let ids = AssemblyItemIds {
        tile_ids: &tile_ids,
        gain_id,
        tmap_id,
        xmp_id,
        extension_id,
    };
    let graph = AssemblyGraph {
        ids,
        removed: removed_graph_ids,
        replaced_tmap_id: removed_graph.replaced_tmap_id,
    };

    let iinf = build_iinf(source, &meta, graph)?;
    let iprp = build_iprp(
        source,
        iprp_header,
        &meta,
        gain,
        graph,
        IprpOptions {
            alternate_icc: assembly.alternate_icc,
            profile: assembly.profile,
            hdr_metadata: assembly.hdr_metadata,
        },
    )?;
    let iref = build_iref(&meta, graph)?;

    let mut idat_payload = existing_idat_payload(source, &meta)?.to_vec();
    let gain_grid_offset =
        u64::try_from(idat_payload.len()).map_err(|_| invalid("native idat offset exceeds u64"))?;
    let gain_grid_payload =
        make_grid_payload(rows, columns, gain.gain_map_width, gain.gain_map_height)?;
    idat_payload.extend_from_slice(&gain_grid_payload);
    let tmap_offset =
        u64::try_from(idat_payload.len()).map_err(|_| invalid("native tmap offset exceeds u64"))?;
    idat_payload.extend_from_slice(assembly.tmap_payload);
    let xmp_offset =
        u64::try_from(idat_payload.len()).map_err(|_| invalid("native XMP offset exceeds u64"))?;
    idat_payload.extend_from_slice(assembly.xmp_payload);
    let extension = if let Some(payload) = &extension_payload {
        let offset = idat_payload.len() as u64;
        idat_payload.extend_from_slice(payload);
        Some((offset, payload.len() as u64))
    } else {
        None
    };
    let idat = make_box(IDAT, &idat_payload)?;

    let gain_grid_length = u64::try_from(gain_grid_payload.len())
        .map_err(|_| invalid("gain-grid payload length exceeds u64"))?;
    let tmap_length = u64::try_from(assembly.tmap_payload.len())
        .map_err(|_| invalid("tmap payload length exceeds u64"))?;
    let xmp_length = u64::try_from(assembly.xmp_payload.len())
        .map_err(|_| invalid("XMP payload length exceeds u64"))?;

    let iloc_version = if maximum_item_id > u32::from(u16::MAX) {
        2
    } else {
        meta.iloc.version.max(1)
    };
    let idat_layout = AppendedIdatLayout {
        gain_grid_offset,
        gain_grid_length,
        tmap_offset,
        tmap_length,
        xmp_offset,
        xmp_length,
        extension,
    };
    let placeholder_locations =
        build_placeholder_locations(&meta, ids, idat_layout, gain, removed_graph_ids)?;
    let placeholder_iloc = make_iloc_box(iloc_version, 4, 4, 0, 0, &placeholder_locations)?;
    let preliminary_meta = build_meta(
        source,
        meta_header,
        &meta_children,
        &iinf,
        &placeholder_iloc,
        &iprp,
        &iref,
        &idat,
    )?;

    let ftyp_part = build_ftyp(source, ftyp)?;
    let original_mdat_payload = source
        .get(mdat.payload_range())
        .ok_or_else(|| invalid("source mdat payload is outside source"))?;

    // Preserve source top-level order. Replacement sizes before mdat determine
    // relocated file-backed offsets whether meta is before or after mdat.
    let new_mdat_box_start = top
        .boxes
        .iter()
        .take_while(|header| header.box_start != mdat.box_start)
        .try_fold(0usize, |offset, header| {
            let replacement_len = if header.kind == FTYP {
                ftyp_part.len()
            } else if header.kind == META {
                preliminary_meta.len()
            } else {
                header.size
            };
            offset
                .checked_add(replacement_len)
                .ok_or_else(|| invalid("native mdat file offset overflows"))
        })?;
    let new_mdat_data_start = new_mdat_box_start
        .checked_add(8)
        .ok_or_else(|| invalid("native mdat data offset overflows"))?;
    let new_mdat_data_start_u64 = u64::try_from(new_mdat_data_start)
        .map_err(|_| invalid("native mdat data offset exceeds u64"))?;
    ensure_u32(new_mdat_data_start_u64, "native mdat data offset")?;

    let final_locations = build_final_locations(
        source,
        &meta,
        mdat,
        MdatRelocation {
            new_data_start: new_mdat_data_start_u64,
            original_payload_len: original_mdat_payload.len(),
        },
        graph,
        idat_layout,
        gain,
    )?;
    let final_iloc = make_iloc_box(iloc_version, 4, 4, 0, 0, &final_locations)?;
    let final_meta = build_meta(
        source,
        meta_header,
        &meta_children,
        &iinf,
        &final_iloc,
        &iprp,
        &iref,
        &idat,
    )?;
    if final_meta.len() != preliminary_meta.len() {
        return Err(invalid(
            "native HEIF iloc rewrite changed meta size unexpectedly",
        ));
    }

    let appended_tile_bytes = gain.tiles.iter().try_fold(0usize, |total, tile| {
        total
            .checked_add(tile.payload.len())
            .ok_or_else(|| invalid("native mdat payload length overflows"))
    })?;
    let final_mdat_payload_len = original_mdat_payload
        .len()
        .checked_add(appended_tile_bytes)
        .ok_or_else(|| invalid("native mdat payload length overflows"))?;
    if final_mdat_payload_len > (u32::MAX as usize).saturating_sub(8) {
        return Err(invalid(
            "native HEIF writer currently requires an mdat that fits a 32-bit box size",
        ));
    }
    let mut final_mdat_payload = Vec::with_capacity(final_mdat_payload_len);
    final_mdat_payload.extend_from_slice(original_mdat_payload);
    for tile in gain.tiles {
        final_mdat_payload.extend_from_slice(tile.payload);
    }
    let final_mdat = make_box(MDAT, &final_mdat_payload)?;
    if final_mdat.len() != final_mdat_payload.len() + 8 {
        return Err(invalid(
            "native HEIF mdat unexpectedly used a large-size header",
        ));
    }

    let trailing = source
        .get(top.trailing_range.clone())
        .ok_or_else(|| invalid("top-level trailing bytes are outside source"))?;
    let output_capacity = top.boxes.iter().try_fold(trailing.len(), |total, header| {
        let replacement_len = if header.kind == FTYP {
            ftyp_part.len()
        } else if header.kind == META {
            final_meta.len()
        } else if header.kind == MDAT {
            final_mdat.len()
        } else {
            header.size
        };
        total
            .checked_add(replacement_len)
            .ok_or_else(|| invalid("native HEIF output size overflows"))
    })?;
    let mut output = Vec::with_capacity(output_capacity);
    for header in &top.boxes {
        if header.kind == FTYP {
            output.extend_from_slice(&ftyp_part);
        } else if header.kind == META {
            output.extend_from_slice(&final_meta);
        } else if header.kind == MDAT {
            output.extend_from_slice(&final_mdat);
        } else {
            output.extend_from_slice(raw_box(source, header, "top-level")?);
        }
    }
    output.extend_from_slice(trailing);

    let structure = crate::validation::validate_gain_map_structure(&output)?;
    if structure.primary_item_id != meta.primary_item_id
        || structure.gain_map_item_id != gain_id
        || structure.tmap_item_id != tmap_id
        || structure.tile_item_ids != tile_ids
    {
        return Err(invalid(
            "native HEIF post-write structure does not match the assembly plan",
        ));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xdremux_format::isobmff::{parse_irot_quarter_turns, parse_ispe_dimensions};

    #[test]
    fn portrait_tmap_uses_display_dimensions_without_repeating_primary_rotation() {
        use xdremux_format::isobmff::{parse_ipco_properties, parse_ipma};
        let mut source = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic"),
        )
        .unwrap();
        let top = scan_top_level_boxes(&source).unwrap();
        let header = top.boxes.iter().find(|b| b.kind == META).unwrap();
        let mut meta = parse_meta_box(&source, header).unwrap();
        let children = parse_boxes(&source, header.data_start + 4..header.data_end).unwrap();
        let iprp = children.iter().find(|b| b.kind == IPRP).unwrap();
        let primary_ispe = associated_property_index(&meta, meta.primary_item_id, ISPE).unwrap();
        let property = meta
            .properties
            .iter()
            .find(|p| p.index == u32::from(primary_ispe))
            .unwrap();
        let dimensions = parse_ispe_dimensions(
            &source,
            &parse_boxes(&source, property.box_range.clone()).unwrap()[0],
        )
        .unwrap();
        let index = meta.properties.len() as u16 + 1;
        let start = source.len();
        source.extend(make_irot_box(3).unwrap());
        meta.properties.push(PropertyInfo {
            index: u32::from(index),
            kind: IROT,
            box_range: start..source.len(),
        });
        meta.ipma
            .entries
            .iter_mut()
            .find(|e| e.item_id == meta.primary_item_id)
            .unwrap()
            .associations
            .push(IpmaAssociation {
                property_index: index,
                essential: true,
            });
        let tile = crate::GainMapTile {
            payload: &[1],
            width: dimensions.0,
            height: dimensions.1,
        };
        let gain = DirectHevcGainMap {
            gain_map_width: dimensions.0,
            gain_map_height: dimensions.1,
            tile_width: dimensions.0,
            tile_height: dimensions.1,
            tiles: std::slice::from_ref(&tile),
            hvcc: &[1],
            profile: crate::GainMapEncodeProfile {
                channels: GainMapChannels::Rgb,
                chroma: ChromaSampling::Yuv444,
                luma_bit_depth: 8,
                chroma_bit_depth: 8,
            },
        };
        let next_id = meta.iinf.entries.iter().map(|i| i.item_id).max().unwrap() + 1;
        let tmap_id = next_id + 2;
        let graph = AssemblyGraph {
            ids: AssemblyItemIds {
                tile_ids: &[next_id],
                gain_id: next_id + 1,
                tmap_id,
                xmp_id: next_id + 3,
                extension_id: None,
            },
            removed: &BTreeSet::new(),
            replaced_tmap_id: None,
        };
        let bytes = build_iprp(&source, iprp, &meta, &gain, graph, IprpOptions::default()).unwrap();
        let root = parse_boxes(&bytes, 0..bytes.len()).unwrap().remove(0);
        let children = parse_boxes(&bytes, root.payload_range()).unwrap();
        let props = parse_ipco_properties(&bytes, &root).unwrap();
        let assocs = parse_ipma(&bytes, children.iter().find(|h| h.kind == IPMA).unwrap()).unwrap();
        let tmap = assocs
            .entries
            .iter()
            .find(|e| e.item_id == tmap_id)
            .unwrap();
        let p = |kind| {
            let index = tmap
                .associations
                .iter()
                .find(|a| {
                    props
                        .iter()
                        .any(|p| p.index == u32::from(a.property_index) && p.kind == kind)
                })
                .unwrap()
                .property_index;
            let property = props.iter().find(|p| p.index == u32::from(index)).unwrap();
            parse_boxes(&bytes, property.box_range.clone())
                .unwrap()
                .remove(0)
        };
        assert_eq!(
            parse_ispe_dimensions(&bytes, &p(ISPE)).unwrap(),
            (dimensions.1, dimensions.0)
        );
        assert_eq!(parse_irot_quarter_turns(&bytes, &p(IROT)).unwrap(), 0);
        assert_eq!(
            assocs
                .entries
                .iter()
                .find(|e| e.item_id == meta.primary_item_id)
                .unwrap(),
            meta.ipma
                .entries
                .iter()
                .find(|e| e.item_id == meta.primary_item_id)
                .unwrap()
        );
        for turns in [Some(0), Some(1), Some(2), Some(3), None] {
            for axis in [None, Some(0), Some(1)] {
                for before in [false, true] {
                    let mut input = source.clone();
                    *input.last_mut().unwrap() = turns.unwrap_or(0);
                    let mut meta = meta.clone();
                    if turns.is_none() {
                        meta.ipma
                            .entries
                            .iter_mut()
                            .find(|e| e.item_id == meta.primary_item_id)
                            .unwrap()
                            .associations
                            .retain(|a| a.property_index != index);
                    }
                    if let Some(axis) = axis {
                        let start = input.len();
                        input.extend(make_box(IMIR, &[axis]).unwrap());
                        let index = meta.properties.len() as u16 + 1;
                        meta.properties.push(PropertyInfo {
                            index: u32::from(index),
                            kind: IMIR,
                            box_range: start..input.len(),
                        });
                        let rotation_index =
                            associated_property_index(&meta, meta.primary_item_id, IROT);
                        let a = &mut meta
                            .ipma
                            .entries
                            .iter_mut()
                            .find(|e| e.item_id == meta.primary_item_id)
                            .unwrap()
                            .associations;
                        let at = if before {
                            rotation_index
                                .and_then(|index| a.iter().position(|a| a.property_index == index))
                                .unwrap_or(a.len())
                        } else {
                            a.len()
                        };
                        a.insert(
                            at,
                            IpmaAssociation {
                                property_index: index,
                                essential: true,
                            },
                        );
                    }
                    let bytes = build_iprp(
                        &input,
                        iprp,
                        &meta,
                        &gain,
                        graph,
                        IprpOptions {
                            profile: Some(HdrGainMapProfile {
                                transfer: HdrTransfer::Pq,
                            }),
                            ..IprpOptions::default()
                        },
                    )
                    .unwrap();
                    let root = parse_boxes(&bytes, 0..bytes.len()).unwrap().remove(0);
                    let props = parse_ipco_properties(&bytes, &root).unwrap();
                    let children = parse_boxes(&bytes, root.payload_range()).unwrap();
                    let associations =
                        parse_ipma(&bytes, children.iter().find(|h| h.kind == IPMA).unwrap())
                            .unwrap();
                    let transforms = |id| {
                        associations
                            .entries
                            .iter()
                            .find(|e| e.item_id == id)
                            .unwrap()
                            .associations
                            .iter()
                            .filter_map(|a| {
                                let p = props
                                    .iter()
                                    .find(|p| p.index == u32::from(a.property_index))
                                    .unwrap();
                                matches!(p.kind.as_bytes(), b"irot" | b"imir")
                                    .then(|| (p.kind, bytes[p.box_range.end - 1]))
                            })
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(
                        transforms(meta.primary_item_id),
                        transforms(graph.ids.gain_id)
                    );
                    assert_eq!(transforms(meta.primary_item_id), transforms(tmap_id));
                    let tmap = associations
                        .entries
                        .iter()
                        .find(|e| e.item_id == tmap_id)
                        .unwrap();
                    let ispe = tmap
                        .associations
                        .iter()
                        .find_map(|a| {
                            props
                                .iter()
                                .find(|p| p.index == u32::from(a.property_index) && p.kind == ISPE)
                        })
                        .unwrap();
                    assert_eq!(
                        parse_ispe_dimensions(
                            &bytes,
                            &parse_boxes(&bytes, ispe.box_range.clone()).unwrap()[0]
                        )
                        .unwrap(),
                        dimensions
                    );
                }
            }
        }
    }

    #[test]
    fn assembly_rejects_empty_metadata_before_parsing_source() {
        let tile = crate::GainMapTile {
            payload: &[1],
            width: 4,
            height: 4,
        };
        let mut hvcc = vec![0u8; 19];
        hvcc[0] = 1;
        hvcc[1] = 4;
        hvcc[16] = 3;
        let gain = DirectHevcGainMap {
            gain_map_width: 4,
            gain_map_height: 4,
            tile_width: 4,
            tile_height: 4,
            tiles: std::slice::from_ref(&tile),
            hvcc: &hvcc,
            profile: crate::GainMapEncodeProfile {
                channels: GainMapChannels::Rgb,
                chroma: ChromaSampling::Yuv444,
                luma_bit_depth: 8,
                chroma_bit_depth: 8,
            },
        };
        assert!(assemble_iso_gain_map_heif(
            &[],
            &IsoGainMapAssembly {
                profile: None,
                alternate_icc: None,
                gain_map: gain,
                tmap_payload: &[],
                xmp_payload: b"xmp",
                hdr_metadata: None,
            },
        )
        .is_err());
    }

    fn make_test_uri_infe_box(item_id: u32, flags: u32, uri: &[u8]) -> Vec<u8> {
        let version = if item_id <= u32::from(u16::MAX) { 2 } else { 3 };
        let mut payload = Vec::new();
        if version == 2 {
            payload.extend_from_slice(&(item_id as u16).to_be_bytes());
        } else {
            payload.extend_from_slice(&item_id.to_be_bytes());
        }
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(b"uri ");
        payload.push(0);
        payload.extend_from_slice(uri);
        payload.push(0);
        make_full_box(INFE, version, flags, &payload).unwrap()
    }

    fn make_test_unnamed_mime_infe_box(item_id: u32, flags: u32, content_type: &[u8]) -> Vec<u8> {
        let version = if item_id <= u32::from(u16::MAX) { 2 } else { 3 };
        let mut payload = Vec::new();
        if version == 2 {
            payload.extend_from_slice(&(item_id as u16).to_be_bytes());
        } else {
            payload.extend_from_slice(&item_id.to_be_bytes());
        }
        payload.extend_from_slice(&0u16.to_be_bytes());
        payload.extend_from_slice(MIME.as_bytes());
        payload.push(0);
        payload.extend_from_slice(content_type);
        payload.push(0);
        make_full_box(INFE, version, flags, &payload).unwrap()
    }

    fn test_tmap_info(max_ratio: f64) -> [f64; 18] {
        [
            1.0,
            1.0,
            1.0,
            0.0,
            max_ratio,
            max_ratio,
            max_ratio,
            1.0,
            1.0,
            1.0,
            1.0 / 64.0,
            1.0 / 64.0,
            1.0 / 64.0,
            1.0 / 64.0,
            1.0 / 64.0,
            1.0 / 64.0,
            1.0,
            max_ratio,
        ]
    }

    fn test_registered_hdr_metadata() -> xdremux_metadata::RegisteredHdrMetadata {
        let mut section = Vec::new();
        section.extend_from_slice(&0_u16.to_be_bytes());
        let dynamic = [1_u8, 0, 0, 0, 0, 0, 0, 0];
        section.extend_from_slice(&(dynamic.len() as u16).to_be_bytes());
        section.extend_from_slice(&dynamic);
        let mut payload = vec![0x26, 0, 4, 0, 7, 2];
        payload.extend_from_slice(&0x0201_0000_u32.to_be_bytes());
        payload.extend_from_slice(&(section.len() as u16).to_be_bytes());
        payload.extend(section);
        xdremux_metadata::RegisteredHdrMetadata::parse_it35(&payload).unwrap()
    }

    /// Inject Apple-style shared `cdsc`/`auxl` items and gain-map-only XMP
    /// descriptors into an existing canonical HEIF container.
    struct InjectedGraphItems {
        exif_id: u32,
        styles_id: u32,
        texture_id: u32,
        face_xmp_id: u32,
        shared_aux_id: u32,
        aux_xmp_id: u32,
        third_party_hdrgm_id: u32,
        gain_only_xmp_id: u32,
        old_hdrgm_xmp_id: u32,
        old_it35_id: u32,
        bytes: Vec<u8>,
    }

    struct InjectedPayloads<'a> {
        styles: &'a [u8],
        texture: &'a [u8],
        face_xmp: &'a [u8],
        shared_aux: &'a [u8],
        aux_xmp: &'a [u8],
        third_party_hdrgm: &'a [u8],
        gain_only_xmp: &'a [u8],
    }

    fn inject_shared_and_gain_map_descriptors(
        canonical: &[u8],
        payloads: &InjectedPayloads<'_>,
    ) -> InjectedGraphItems {
        let structure = crate::validation::validate_gain_map_structure(canonical).unwrap();
        let top = scan_top_level_boxes(canonical).unwrap();
        let meta_header = one_top_level(&top.boxes, META, "meta").unwrap();
        let mdat = one_top_level(&top.boxes, MDAT, "mdat").unwrap();
        let meta = parse_meta_box(canonical, meta_header).unwrap();
        let meta_children =
            parse_boxes(canonical, meta_header.data_start + 4..meta_header.data_end).unwrap();

        let exif_id = meta
            .iinf
            .entries
            .iter()
            .find(|item| item.item_type == Some(FourCC::new(*b"Exif")))
            .expect("fixture must contain an Exif item")
            .item_id;
        let old_hdrgm_xmp_id = meta
            .iinf
            .entries
            .iter()
            .find(|item| item.item_type == Some(MIME))
            .expect("canonical HEIF must contain an hdrgm-xmp item")
            .item_id;
        let old_it35_id = meta
            .iinf
            .entries
            .iter()
            .find(|item| item.item_type == Some(FourCC::new(*b"it35")))
            .expect("canonical HEIF must contain an it35 item")
            .item_id;

        let mut next_id = meta.iinf.entries.iter().map(|i| i.item_id).max().unwrap() + 1;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };
        let styles_id = alloc();
        let texture_id = alloc();
        let face_xmp_id = alloc();
        let third_party_hdrgm_id = alloc();
        let gain_only_xmp_id = alloc();
        let shared_aux_id = alloc();
        let aux_xmp_id = alloc();

        let mut iinf_entries: Vec<Vec<u8>> = meta
            .iinf
            .entries
            .iter()
            .map(|item| canonical[item.box_range.clone()].to_vec())
            .collect();
        iinf_entries.push(make_test_uri_infe_box(
            styles_id,
            1,
            b"tag:apple.com,2023:photo:metadata:styles",
        ));
        iinf_entries.push(make_test_uri_infe_box(
            texture_id,
            1,
            b"tag:apple.com,2026:photo:metadata:texture_styles",
        ));
        iinf_entries.push(make_test_unnamed_mime_infe_box(
            face_xmp_id,
            1,
            b"application/rdf+xml",
        ));
        iinf_entries.push(make_infe_box(shared_aux_id, HVC1, 1).unwrap());
        iinf_entries.push(make_test_unnamed_mime_infe_box(
            aux_xmp_id,
            1,
            b"application/rdf+xml",
        ));
        iinf_entries.push(make_test_unnamed_mime_infe_box(
            third_party_hdrgm_id,
            1,
            b"application/rdf+xml",
        ));
        iinf_entries.push(make_test_unnamed_mime_infe_box(
            gain_only_xmp_id,
            1,
            b"application/rdf+xml",
        ));
        let iinf = make_iinf_box(meta.iinf.version, &iinf_entries).unwrap();

        let mut iref_entries = meta.iref.as_ref().unwrap().entries.clone();
        let mut linked_exif = false;
        for reference in &mut iref_entries {
            if reference.kind == CDSC && reference.from_item_id == exif_id {
                if !reference.to_item_ids.contains(&structure.tmap_item_id) {
                    reference.to_item_ids.push(structure.tmap_item_id);
                }
                linked_exif = true;
            }
        }
        assert!(linked_exif, "fixture Exif must have an existing cdsc edge");
        let primary_and_tmap = vec![structure.primary_item_id, structure.tmap_item_id];
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: styles_id,
            to_item_ids: primary_and_tmap.clone(),
        });
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: texture_id,
            to_item_ids: primary_and_tmap.clone(),
        });
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: face_xmp_id,
            to_item_ids: primary_and_tmap.clone(),
        });
        iref_entries.push(IrefEntry {
            kind: AUXL,
            from_item_id: shared_aux_id,
            to_item_ids: primary_and_tmap.clone(),
        });
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: aux_xmp_id,
            to_item_ids: vec![shared_aux_id],
        });
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: third_party_hdrgm_id,
            to_item_ids: primary_and_tmap,
        });
        iref_entries.push(IrefEntry {
            kind: CDSC,
            from_item_id: gain_only_xmp_id,
            to_item_ids: vec![structure.gain_map_item_id],
        });
        let iref = make_iref_box(meta.iref.as_ref().unwrap().version, &iref_entries).unwrap();

        let mut idat_payload = existing_idat_payload(canonical, &meta).unwrap().to_vec();
        let mut appended_locs = Vec::new();
        for (item_id, payload) in [
            (styles_id, payloads.styles),
            (texture_id, payloads.texture),
            (face_xmp_id, payloads.face_xmp),
            (shared_aux_id, payloads.shared_aux),
            (aux_xmp_id, payloads.aux_xmp),
            (third_party_hdrgm_id, payloads.third_party_hdrgm),
            (gain_only_xmp_id, payloads.gain_only_xmp),
        ] {
            let offset = idat_payload.len() as u64;
            idat_payload.extend_from_slice(payload);
            appended_locs.push(IlocEntry {
                item_id,
                construction_method: 1,
                data_reference_index: 0,
                base_offset: 0,
                extents: vec![IlocExtent {
                    index: None,
                    offset,
                    length: payload.len() as u64,
                }],
            });
        }
        let idat = make_box(IDAT, &idat_payload).unwrap();

        let iprp_header = child(&meta_children, IPRP, "meta").unwrap();
        let iprp = raw_box(canonical, iprp_header, "iprp").unwrap();

        let mut placeholder_locs: Vec<IlocEntry> = meta
            .iloc
            .entries
            .iter()
            .map(|e| normalized_existing_location(e, true).unwrap())
            .collect();
        placeholder_locs.extend(appended_locs.iter().cloned());
        placeholder_locs.sort_by_key(|e| e.item_id);
        let placeholder_iloc = make_iloc_box(1, 4, 4, 0, 0, &placeholder_locs).unwrap();
        let preliminary_meta = build_meta(
            canonical,
            meta_header,
            &meta_children,
            &iinf,
            &placeholder_iloc,
            iprp,
            &iref,
            &idat,
        )
        .unwrap();

        let new_mdat_box_start: usize = top
            .boxes
            .iter()
            .take_while(|h| h.box_start != mdat.box_start)
            .map(|h| {
                if h.kind == META {
                    preliminary_meta.len()
                } else {
                    h.size
                }
            })
            .sum();
        let new_mdat_data_start = (new_mdat_box_start + 8) as u64;
        let old_mdat_data_start = mdat.data_start as u64;

        let mut final_locs: Vec<IlocEntry> = meta
            .iloc
            .entries
            .iter()
            .map(|e| {
                let mut entry = normalized_existing_location(e, false).unwrap();
                if entry.construction_method == 0 {
                    for extent in &mut entry.extents {
                        extent.offset = new_mdat_data_start + (extent.offset - old_mdat_data_start);
                    }
                }
                entry
            })
            .collect();
        final_locs.extend(appended_locs);
        final_locs.sort_by_key(|e| e.item_id);
        let final_iloc = make_iloc_box(1, 4, 4, 0, 0, &final_locs).unwrap();
        let final_meta = build_meta(
            canonical,
            meta_header,
            &meta_children,
            &iinf,
            &final_iloc,
            iprp,
            &iref,
            &idat,
        )
        .unwrap();
        assert_eq!(final_meta.len(), preliminary_meta.len());

        let mut output = Vec::new();
        for header in &top.boxes {
            if header.kind == META {
                output.extend_from_slice(&final_meta);
            } else {
                output.extend_from_slice(raw_box(canonical, header, "top").unwrap());
            }
        }
        output.extend_from_slice(&canonical[top.trailing_range.clone()]);

        InjectedGraphItems {
            exif_id,
            styles_id,
            texture_id,
            face_xmp_id,
            shared_aux_id,
            aux_xmp_id,
            third_party_hdrgm_id,
            gain_only_xmp_id,
            old_hdrgm_xmp_id,
            old_it35_id,
            bytes: output,
        }
    }

    fn read_heif_item_payload(heif: &[u8], item_id: u32) -> Option<Vec<u8>> {
        let top = scan_top_level_boxes(heif).unwrap();
        let meta_header = one_top_level(&top.boxes, META, "meta").unwrap();
        let meta = parse_meta_box(heif, meta_header).unwrap();
        let location = meta.iloc.entries.iter().find(|e| e.item_id == item_id)?;
        Some(crate::validation::item_payload(heif, meta.idat.as_ref(), location).unwrap())
    }

    #[test]
    fn replacing_canonical_gain_map_preserves_shared_cdsc_and_auxl_while_dropping_replaced_hdr_descriptors(
    ) {
        let source = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic"),
        )
        .unwrap();
        let geometry = crate::primary_coded_geometry(&source).unwrap();
        let primary_sig = crate::primary_image_signature(&source).unwrap();

        let mut hvcc = vec![0u8; 19];
        hvcc[0] = 1;
        hvcc[1] = 4;
        hvcc[16] = 3;
        let tile = crate::GainMapTile {
            payload: &[0x26, 0x01, 0xaf, 0x08],
            width: geometry.width,
            height: geometry.height,
        };
        let gain = DirectHevcGainMap {
            gain_map_width: geometry.width,
            gain_map_height: geometry.height,
            tile_width: geometry.width,
            tile_height: geometry.height,
            tiles: std::slice::from_ref(&tile),
            hvcc: &hvcc,
            profile: crate::GainMapEncodeProfile {
                channels: GainMapChannels::Rgb,
                chroma: ChromaSampling::Yuv444,
                luma_bit_depth: 8,
                chroma_bit_depth: 8,
            },
        };

        let info_v1 = test_tmap_info(4.0);
        let tmap_v1 = xdremux_metadata::make_apple_tmap_payload(&info_v1).unwrap();
        let xmp_v1 = xdremux_metadata::make_hdrgm_xmp(&info_v1).unwrap();
        let static_meta = HdrStaticMetadata::default();
        let registered = test_registered_hdr_metadata();
        let initial_canonical = crate::assemble_iso_gain_map_heif(
            &source,
            &IsoGainMapAssembly {
                gain_map: gain,
                tmap_payload: &tmap_v1,
                xmp_payload: &xmp_v1,
                alternate_icc: None,
                profile: None,
                hdr_metadata: Some(HdrMetadataAssembly {
                    static_metadata: &static_meta,
                    registered_metadata: Some(&registered),
                }),
            },
        )
        .unwrap();

        let styles_payload = b"bplist00styles-metadata-payload";
        let texture_payload = b"bplist00texture-metadata-payload";
        let face_xmp_payload = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:apple-fi="http://ns.apple.com/faceinfo/1.0/"/></rdf:RDF></x:xmpmeta>"#;
        let shared_aux_payload = b"synthetic-aux-image-bytes";
        let aux_xmp_payload = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:fsincMattes="http://ns.apple.com/fsinc/1.0/"/></rdf:RDF></x:xmpmeta>"#;
        let third_party_hdrgm_payload = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0"/></rdf:RDF></x:xmpmeta>"#;
        let gain_only_xmp_payload = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/" HDRGainMap:HDRGainMapHeadroom="2.0"/></rdf:RDF></x:xmpmeta>"#;

        let injected = inject_shared_and_gain_map_descriptors(
            &initial_canonical,
            &InjectedPayloads {
                styles: styles_payload,
                texture: texture_payload,
                face_xmp: face_xmp_payload,
                shared_aux: shared_aux_payload,
                aux_xmp: aux_xmp_payload,
                third_party_hdrgm: third_party_hdrgm_payload,
                gain_only_xmp: gain_only_xmp_payload,
            },
        );
        let original_exif_bytes = read_heif_item_payload(&injected.bytes, injected.exif_id)
            .expect("source Exif bytes must be readable");
        let old_structure =
            crate::validation::validate_gain_map_structure(&injected.bytes).unwrap();

        let info_v2 = test_tmap_info(8.0);
        let tmap_v2 = xdremux_metadata::make_apple_tmap_payload(&info_v2).unwrap();
        let xmp_v2 = xdremux_metadata::make_hdrgm_xmp(&info_v2).unwrap();
        let replaced = crate::assemble_iso_gain_map_heif(
            &injected.bytes,
            &IsoGainMapAssembly {
                gain_map: gain,
                tmap_payload: &tmap_v2,
                xmp_payload: &xmp_v2,
                alternate_icc: None,
                profile: None,
                hdr_metadata: None,
            },
        )
        .unwrap();

        let new_semantics = crate::validation::validate_gain_map_semantics(&replaced).unwrap();
        let new_structure = &new_semantics.structure;
        assert_eq!(
            crate::primary_image_signature(&replaced).unwrap(),
            primary_sig
        );
        assert!(
            (new_semantics.metadata.hdr_capacity_max - 3.0).abs() < 1e-4,
            "replaced tmap should reflect the new 8x (3-stop) headroom"
        );

        let top = scan_top_level_boxes(&replaced).unwrap();
        let meta_header = one_top_level(&top.boxes, META, "meta").unwrap();
        let meta = parse_meta_box(&replaced, meta_header).unwrap();
        let iref = meta.iref.as_ref().expect("replaced HEIF must have iref");

        let item_ids: BTreeSet<u32> = meta.iinf.entries.iter().map(|i| i.item_id).collect();
        for (label, id, expected_bytes) in [
            ("Exif", injected.exif_id, original_exif_bytes.as_slice()),
            (
                "Apple Styles uri",
                injected.styles_id,
                styles_payload.as_slice(),
            ),
            (
                "Apple Texture uri",
                injected.texture_id,
                texture_payload.as_slice(),
            ),
            (
                "Face Regions XMP",
                injected.face_xmp_id,
                face_xmp_payload.as_slice(),
            ),
            (
                "shared auxl item",
                injected.shared_aux_id,
                shared_aux_payload.as_slice(),
            ),
            (
                "unrelated aux XMP",
                injected.aux_xmp_id,
                aux_xmp_payload.as_slice(),
            ),
        ] {
            assert!(
                item_ids.contains(&id),
                "shared/unrelated {label} item {id} must be preserved across gain-map replacement"
            );
            assert_eq!(
                read_heif_item_payload(&replaced, id).as_deref(),
                Some(expected_bytes),
                "preserved {label} item {id} must retain identical bytes"
            );
        }

        let expected_shared_targets =
            vec![new_structure.primary_item_id, new_structure.tmap_item_id];
        for (label, kind, id) in [
            ("Exif", CDSC, injected.exif_id),
            ("Apple Styles uri", CDSC, injected.styles_id),
            ("Apple Texture uri", CDSC, injected.texture_id),
            ("Face Regions XMP", CDSC, injected.face_xmp_id),
            ("shared auxl item", AUXL, injected.shared_aux_id),
        ] {
            assert!(
                iref.entries.iter().any(|reference| {
                    reference.kind == kind
                        && reference.from_item_id == id
                        && reference.to_item_ids == expected_shared_targets
                }),
                "{label} item {id} must have {kind} remapped to [primary, new_tmap]"
            );
        }
        assert!(
            iref.entries.iter().any(|reference| {
                reference.kind == CDSC
                    && reference.from_item_id == injected.aux_xmp_id
                    && reference.to_item_ids == vec![injected.shared_aux_id]
            }),
            "unrelated aux XMP cdsc edge must stay intact"
        );

        for (label, stale_id) in [
            ("old tmap", old_structure.tmap_item_id),
            ("old gain map", old_structure.gain_map_item_id),
            ("old hdrgm-xmp", injected.old_hdrgm_xmp_id),
            ("third-party hdrgm XMP", injected.third_party_hdrgm_id),
            ("gain-map-only HDRGainMap XMP", injected.gain_only_xmp_id),
            ("old it35", injected.old_it35_id),
        ] {
            assert!(
                !item_ids.contains(&stale_id),
                "replaced {label} item {stale_id} must be removed"
            );
        }
        assert!(
            !meta
                .iinf
                .entries
                .iter()
                .any(|item| item.item_type == Some(FourCC::new(*b"it35"))),
            "no stale it35 item should remain"
        );
        let mime_items: Vec<u32> = meta
            .iinf
            .entries
            .iter()
            .filter(|item| item.item_type == Some(MIME))
            .map(|item| item.item_id)
            .collect();
        assert_eq!(
            mime_items.len(),
            3,
            "expected preserved Face Regions XMP, unrelated aux XMP, and exactly one new hdrgm-xmp; got {mime_items:?}"
        );
        let new_hdrgm_ids: Vec<u32> = mime_items
            .iter()
            .copied()
            .filter(|id| *id != injected.face_xmp_id && *id != injected.aux_xmp_id)
            .collect();
        assert_eq!(new_hdrgm_ids.len(), 1);
        assert_eq!(
            read_heif_item_payload(&replaced, new_hdrgm_ids[0]).as_deref(),
            Some(xmp_v2.as_slice())
        );
        let new_graph_ids: BTreeSet<u32> = new_structure
            .tile_item_ids
            .iter()
            .copied()
            .chain([
                new_structure.gain_map_item_id,
                new_structure.tmap_item_id,
                new_hdrgm_ids[0],
            ])
            .collect();
        let stale_graph_ids: BTreeSet<u32> = old_structure
            .tile_item_ids
            .iter()
            .copied()
            .chain([
                old_structure.gain_map_item_id,
                old_structure.tmap_item_id,
                injected.old_hdrgm_xmp_id,
                injected.third_party_hdrgm_id,
                injected.gain_only_xmp_id,
                injected.old_it35_id,
            ])
            .collect();
        for stale_id in &stale_graph_ids {
            assert!(
                !item_ids.contains(stale_id) || new_graph_ids.contains(stale_id),
                "stale replaced item {stale_id} must be removed and not left orphaned"
            );
        }
        for mime_id in &mime_items {
            let payload = read_heif_item_payload(&replaced, *mime_id).unwrap();
            assert_ne!(payload.as_slice(), third_party_hdrgm_payload.as_slice());
            assert_ne!(payload.as_slice(), gain_only_xmp_payload.as_slice());
            assert_ne!(payload.as_slice(), xmp_v1.as_slice());
        }

        // Replacing a second time must also replace XDRemux's own hdrgm-xmp
        // cleanly (even with a non-XML test payload) without dropping shared items.
        let xmp_v3 = b"custom-xmp-v3";
        let replaced_again = crate::assemble_iso_gain_map_heif(
            &replaced,
            &IsoGainMapAssembly {
                gain_map: gain,
                tmap_payload: &tmap_v1,
                xmp_payload: xmp_v3,
                alternate_icc: None,
                profile: None,
                hdr_metadata: None,
            },
        )
        .unwrap();
        let third_structure =
            crate::validation::validate_gain_map_structure(&replaced_again).unwrap();
        let third_top = scan_top_level_boxes(&replaced_again).unwrap();
        let third_meta = parse_meta_box(
            &replaced_again,
            one_top_level(&third_top.boxes, META, "meta").unwrap(),
        )
        .unwrap();
        let third_mime_items: Vec<u32> = third_meta
            .iinf
            .entries
            .iter()
            .filter(|item| item.item_type == Some(MIME))
            .map(|item| item.item_id)
            .collect();
        assert_eq!(
            third_mime_items.len(),
            3,
            "repeated replacement must replace hdrgm-xmp without duplicating it; got {third_mime_items:?}"
        );
        let third_hdrgm_id = *third_mime_items
            .iter()
            .find(|&&id| id != injected.face_xmp_id && id != injected.aux_xmp_id)
            .unwrap();
        assert_eq!(
            read_heif_item_payload(&replaced_again, third_hdrgm_id).as_deref(),
            Some(xmp_v3.as_slice())
        );
        let third_iref = third_meta.iref.as_ref().unwrap();
        assert!(third_iref.entries.iter().any(|reference| {
            reference.kind == CDSC
                && reference.from_item_id == injected.exif_id
                && reference.to_item_ids
                    == vec![
                        third_structure.primary_item_id,
                        third_structure.tmap_item_id,
                    ]
        }));
        assert_eq!(
            read_heif_item_payload(&replaced_again, injected.styles_id).as_deref(),
            Some(styles_payload.as_slice())
        );

        // Replacing an XDRemux output whose hdrgm-xmp payload is non-XML still
        // removes that hdrgm-xmp via its infe item_name without duplication.
        let xmp_v4 = b"custom-xmp-v4";
        let replaced_non_xml = crate::assemble_iso_gain_map_heif(
            &replaced_again,
            &IsoGainMapAssembly {
                gain_map: gain,
                tmap_payload: &tmap_v2,
                xmp_payload: xmp_v4,
                alternate_icc: None,
                profile: None,
                hdr_metadata: None,
            },
        )
        .unwrap();
        let fourth_structure =
            crate::validation::validate_gain_map_structure(&replaced_non_xml).unwrap();
        let fourth_top = scan_top_level_boxes(&replaced_non_xml).unwrap();
        let fourth_meta = parse_meta_box(
            &replaced_non_xml,
            one_top_level(&fourth_top.boxes, META, "meta").unwrap(),
        )
        .unwrap();
        let fourth_mime_items: Vec<u32> = fourth_meta
            .iinf
            .entries
            .iter()
            .filter(|item| item.item_type == Some(MIME))
            .map(|item| item.item_id)
            .collect();
        assert_eq!(
            fourth_mime_items.len(),
            3,
            "non-XML hdrgm-xmp must still be replaced cleanly via infe item_name; got {fourth_mime_items:?}"
        );
        let fourth_hdrgm_id = *fourth_mime_items
            .iter()
            .find(|&&id| id != injected.face_xmp_id && id != injected.aux_xmp_id)
            .unwrap();
        assert_eq!(
            read_heif_item_payload(&replaced_non_xml, fourth_hdrgm_id).as_deref(),
            Some(xmp_v4.as_slice())
        );
        assert!(fourth_meta
            .iref
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .any(|reference| {
                reference.kind == CDSC
                    && reference.from_item_id == injected.face_xmp_id
                    && reference.to_item_ids
                        == vec![
                            fourth_structure.primary_item_id,
                            fourth_structure.tmap_item_id,
                        ]
            }));
    }
}
