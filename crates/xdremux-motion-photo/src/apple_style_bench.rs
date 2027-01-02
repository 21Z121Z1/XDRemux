//! Lossless MOV style resource stripping, inspection, and single-variable
//! ablation splicing for paired Live Photo Styles benchmarks (P0).
//!
//! Every rewrite preserves original `mdat` bytes and chunk offsets verbatim by
//! keeping primary video, audio, and `still-image-time` tracks untouched (and
//! replacing any non-trailing `moov` header with an equal-length `free` box).

use xdremux_format::isobmff::{make_box, parse_boxes, BoxHeader};
use xdremux_format::{FormatError, FourCC};

use crate::apple_style_movie::{
    box_child, count_usize, four, invalid, metadata_sample_entry, push32, track_id, u32_at, wrap,
    DerivedTrack, SMART_STYLE_INFO_KEY, TEXTURE_STYLE_INFO_KEY,
};

type Result<T> = std::result::Result<T, FormatError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedAuxTrack {
    pub track_id: u32,
    pub vmap_target: Option<u32>,
    pub tag: String,
    pub width: u16,
    pub height: u16,
    pub timescale: u32,
    pub deltas: Vec<u32>,
    pub sample_entry: Vec<u8>,
    pub samples: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedMetadataTrack {
    pub track_id: u32,
    pub key: String,
    pub timescale: u32,
    pub deltas: Vec<u32>,
    /// Unwrapped binary plist payloads (without the 8-byte boxed metadata header).
    pub plists: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedLiveStyleMovie {
    pub primary_track_id: u32,
    pub static_style_keys: Vec<String>,
    pub aux_tracks: Vec<ExtractedAuxTrack>,
    pub metadata_tracks: Vec<ExtractedMetadataTrack>,
}

/// Specifies which tracks to strip from a native reference MOV and replace with
/// candidate tracks for single-variable ablation experiments.
#[derive(Debug, Clone, Default)]
pub struct LiveStyleTrackSplice {
    /// Auxiliary `udta/tagc` tags (or exact matches) to remove from the base movie.
    pub remove_aux_tags: Vec<String>,
    /// Timed metadata key names (e.g. `com.apple.quicktime.smartstyle-info`) to remove.
    pub remove_metadata_keys: Vec<String>,
    /// Replacement auxiliary video tracks to append.
    pub add_aux_tracks: Vec<ExtractedAuxTrack>,
    /// Replacement timed metadata tracks to append.
    pub add_metadata_tracks: Vec<ExtractedMetadataTrack>,
}

/// Return true if a QuickTime `udta/tagc` string identifies a SmartStyle or
/// semantic matte video map track.
pub fn is_style_or_matte_aux_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.contains("smart-style")
        || lower.contains("smartstyle")
        || lower.contains("portrait-effects-matte")
        || lower.contains("portraiteffectsmatte")
        || lower.contains("segmentation")
        || lower.contains("matte")
        || lower.ends_with(".person")
        || lower.ends_with(".skin")
        || lower.ends_with(".sky")
}

/// Return true if an `auxv` `tagc` belongs to a semantic matte (Person, Skin, or Sky).
pub fn is_semantic_matte_aux_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    !lower.contains("linear-thumbnail")
        && !lower.contains("delta-map")
        && (lower.contains("portrait-effects-matte")
            || lower.contains("portraiteffectsmatte")
            || lower.contains("skin")
            || lower.contains("sky")
            || lower.contains("person")
            || lower.contains("matte"))
}

fn is_static_style_key(key: &str) -> bool {
    key.starts_with("com.apple.quicktime.smartstyle.")
        || key.starts_with("com.apple.quicktime.texturestyle.")
}

fn u16_at(data: &[u8], at: usize) -> Result<u16> {
    let bytes = data
        .get(at..at + 2)
        .ok_or_else(|| invalid("truncated 16-bit integer"))?;
    Ok(u16::from_be_bytes(bytes.try_into().unwrap()))
}

fn u64_at(data: &[u8], at: usize) -> Result<u64> {
    let bytes = data
        .get(at..at + 8)
        .ok_or_else(|| invalid("truncated 64-bit integer"))?;
    Ok(u64::from_be_bytes(bytes.try_into().unwrap()))
}

fn track_handler_subtype(movie: &[u8], track: &BoxHeader) -> Result<[u8; 4]> {
    let children = parse_boxes(movie, track.payload_range())?;
    let mdia = box_child(&children, b"mdia")?;
    let media = parse_boxes(movie, mdia.payload_range())?;
    let hdlr = &movie[box_child(&media, b"hdlr")?.payload_range()];
    let subtype = hdlr
        .get(8..12)
        .ok_or_else(|| invalid("truncated hdlr box"))?;
    Ok(subtype.try_into().unwrap())
}

fn track_tagc(movie: &[u8], track: &BoxHeader) -> Result<Option<String>> {
    let children = parse_boxes(movie, track.payload_range())?;
    let Some(udta) = children.iter().find(|b| b.kind == four(b"udta")) else {
        return Ok(None);
    };
    let udta_children = parse_boxes(movie, udta.payload_range())?;
    if let Some(tagc) = udta_children.iter().find(|b| b.kind == four(b"tagc")) {
        let raw = &movie[tagc.payload_range()];
        // Some QuickTime writers prefix tagc with 4 zero bytes (full-box style)
        // while Apple's auxv tagc stores raw UTF-8 directly.
        let trimmed = raw
            .strip_prefix(&[0, 0, 0, 0])
            .unwrap_or(raw)
            .trim_ascii_end();
        let trimmed = trimmed.strip_suffix(&[0]).unwrap_or(trimmed);
        return Ok(Some(String::from_utf8_lossy(trimmed).into_owned()));
    }
    Ok(None)
}

fn track_vmap_target(movie: &[u8], track: &BoxHeader) -> Result<Option<u32>> {
    let children = parse_boxes(movie, track.payload_range())?;
    let Some(tref) = children.iter().find(|b| b.kind == four(b"tref")) else {
        return Ok(None);
    };
    let refs = parse_boxes(movie, tref.payload_range())?;
    let Some(vmap) = refs.iter().find(|b| b.kind == four(b"vmap")) else {
        return Ok(None);
    };
    let payload = &movie[vmap.payload_range()];
    if payload.len() >= 4 {
        Ok(Some(u32_at(payload, 0)?))
    } else {
        Ok(None)
    }
}

fn track_mebx_keys(movie: &[u8], track: &BoxHeader) -> Result<Vec<String>> {
    let children = parse_boxes(movie, track.payload_range())?;
    let mdia = box_child(&children, b"mdia")?;
    let media = parse_boxes(movie, mdia.payload_range())?;
    let minf = box_child(&media, b"minf")?;
    let minf_children = parse_boxes(movie, minf.payload_range())?;
    let stbl = box_child(&minf_children, b"stbl")?;
    let tables = parse_boxes(movie, stbl.payload_range())?;
    let stsd = box_child(&tables, b"stsd")?;
    if stsd.data_end < stsd.data_start + 8 {
        return Err(invalid("truncated stsd box"));
    }
    let entries = parse_boxes(movie, stsd.data_start + 8..stsd.data_end)?;
    let mut names = Vec::new();
    for entry in entries {
        if entry.kind != four(b"mebx") || entry.data_end < entry.data_start + 8 {
            continue;
        }
        let mebx_children = parse_boxes(movie, entry.data_start + 8..entry.data_end)?;
        for keys_box in mebx_children.iter().filter(|b| b.kind == four(b"keys")) {
            let local_entries = parse_boxes(movie, keys_box.payload_range())?;
            for local in local_entries {
                let fields = parse_boxes(movie, local.payload_range())?;
                if let Some(keyd) = fields.iter().find(|b| b.kind == four(b"keyd")) {
                    let body = &movie[keyd.payload_range()];
                    if let Some(name_bytes) = body.strip_prefix(b"mdta") {
                        names.push(String::from_utf8_lossy(name_bytes).into_owned());
                    }
                }
            }
        }
    }
    Ok(names)
}

fn mdhd_timescale(data: &[u8]) -> Result<u32> {
    match data.first() {
        Some(0) => u32_at(data, 12),
        Some(1) => u32_at(data, 20),
        _ => Err(invalid("unsupported mdhd version")),
    }
}

struct RawTrackSamples {
    timescale: u32,
    deltas: Vec<u32>,
    sample_entry: Vec<u8>,
    samples: Vec<Vec<u8>>,
}

fn read_track_samples(movie: &[u8], track: &BoxHeader) -> Result<RawTrackSamples> {
    let children = parse_boxes(movie, track.payload_range())?;
    let mdia = box_child(&children, b"mdia")?;
    let media = parse_boxes(movie, mdia.payload_range())?;
    let mdhd = &movie[box_child(&media, b"mdhd")?.payload_range()];
    let timescale = mdhd_timescale(mdhd)?;
    let minf = box_child(&media, b"minf")?;
    let minf_children = parse_boxes(movie, minf.payload_range())?;
    let stbl = box_child(&minf_children, b"stbl")?;
    let tables = parse_boxes(movie, stbl.payload_range())?;

    let stsd = box_child(&tables, b"stsd")?;
    if stsd.data_end < stsd.data_start + 8 {
        return Err(invalid("truncated stsd"));
    }
    let stsd_entries = parse_boxes(movie, stsd.data_start + 8..stsd.data_end)?;
    let sample_entry = stsd_entries
        .first()
        .map(|entry| movie[entry.box_range()].to_vec())
        .ok_or_else(|| invalid("empty stsd"))?;

    // Parse stts (sample deltas)
    let stts = &movie[box_child(&tables, b"stts")?.payload_range()];
    let stts_count = u32_at(stts, 4)? as usize;
    let mut deltas = Vec::new();
    for i in 0..stts_count {
        let base = 8 + i * 8;
        let run_count = u32_at(stts, base)? as usize;
        let delta = u32_at(stts, base + 4)?;
        if deltas.len().saturating_add(run_count) > 200_000 {
            return Err(invalid("stts sample count exceeds safety limit"));
        }
        deltas.extend(std::iter::repeat_n(delta, run_count));
    }

    // Parse stsz (sample sizes)
    let stsz = &movie[box_child(&tables, b"stsz")?.payload_range()];
    let default_size = u32_at(stsz, 4)?;
    let sample_count = u32_at(stsz, 8)? as usize;
    if sample_count > 200_000 {
        return Err(invalid("stsz sample count exceeds safety limit"));
    }
    let mut sizes = Vec::with_capacity(sample_count);
    if default_size != 0 {
        sizes.resize(sample_count, default_size);
    } else {
        for i in 0..sample_count {
            sizes.push(u32_at(stsz, 12 + i * 4)?);
        }
    }

    // Parse stco or co64 (chunk offsets)
    let chunk_offsets: Vec<u64> =
        if let Some(stco) = tables.iter().find(|b| b.kind == four(b"stco")) {
            let body = &movie[stco.payload_range()];
            let count = u32_at(body, 4)? as usize;
            let mut offsets = Vec::with_capacity(count);
            for i in 0..count {
                offsets.push(u64::from(u32_at(body, 8 + i * 4)?));
            }
            offsets
        } else if let Some(co64) = tables.iter().find(|b| b.kind == four(b"co64")) {
            let body = &movie[co64.payload_range()];
            let count = u32_at(body, 4)? as usize;
            let mut offsets = Vec::with_capacity(count);
            for i in 0..count {
                offsets.push(u64_at(body, 8 + i * 8)?);
            }
            offsets
        } else {
            return Err(invalid("missing stco/co64 chunk offset table"));
        };

    // Parse stsc (sample-to-chunk runs)
    let stsc = &movie[box_child(&tables, b"stsc")?.payload_range()];
    let stsc_count = u32_at(stsc, 4)? as usize;
    let mut runs = Vec::with_capacity(stsc_count);
    for i in 0..stsc_count {
        let base = 8 + i * 12;
        let first_chunk = u32_at(stsc, base)? as usize;
        let samples_per_chunk = u32_at(stsc, base + 4)? as usize;
        if first_chunk == 0 {
            return Err(invalid("invalid zero first_chunk in stsc"));
        }
        runs.push((first_chunk - 1, samples_per_chunk));
    }

    // Materialize samples
    let mut samples = Vec::with_capacity(sample_count);
    let mut sample_idx = 0usize;
    for (run_idx, &(start_chunk, spc)) in runs.iter().enumerate() {
        let end_chunk = runs
            .get(run_idx + 1)
            .map_or(chunk_offsets.len(), |&(next, _)| next);
        for &chunk_offset in &chunk_offsets[start_chunk..end_chunk.min(chunk_offsets.len())] {
            let mut cursor =
                usize::try_from(chunk_offset).map_err(|_| FormatError::overflow("MOV sample"))?;
            for _ in 0..spc {
                if sample_idx >= sample_count {
                    break;
                }
                let size = sizes[sample_idx] as usize;
                let end = cursor
                    .checked_add(size)
                    .ok_or_else(|| FormatError::overflow("MOV sample"))?;
                let bytes = movie
                    .get(cursor..end)
                    .ok_or_else(|| invalid("sample extends past movie EOF"))?;
                samples.push(bytes.to_vec());
                cursor = end;
                sample_idx += 1;
            }
        }
    }
    if samples.len() != sample_count {
        return Err(invalid("sample table count mismatch"));
    }
    Ok(RawTrackSamples {
        timescale,
        deltas,
        sample_entry,
        samples,
    })
}

fn unwrap_boxed_metadata_sample(sample: &[u8]) -> Result<Vec<u8>> {
    if sample.len() < 8 {
        return Err(invalid("truncated boxed metadata sample"));
    }
    let atom_len = u32_at(sample, 0)? as usize;
    if atom_len < 8 || atom_len > sample.len() {
        return Err(invalid("invalid boxed metadata sample length"));
    }
    Ok(sample[8..atom_len].to_vec())
}

fn strip_static_style_metadata(data: &[u8], meta: &BoxHeader) -> Result<Vec<u8>> {
    let children = parse_boxes(data, meta.payload_range())?;
    let Some(keys_box) = children.iter().find(|b| b.kind == four(b"keys")) else {
        return Ok(data[meta.box_range()].to_vec());
    };
    let Some(items_box) = children.iter().find(|b| b.kind == four(b"ilst")) else {
        return Ok(data[meta.box_range()].to_vec());
    };
    let original_keys = &data[keys_box.payload_range()];
    if original_keys.len() < 8 {
        return Err(invalid("truncated meta keys box"));
    }
    let original_count = u32_at(original_keys, 4)?;
    let parsed_keys = parse_boxes(data, keys_box.data_start + 8..keys_box.data_end)?;
    if usize::try_from(original_count).ok() != Some(parsed_keys.len()) {
        return Err(invalid("invalid meta keys count"));
    }
    let mut new_keys = original_keys[..8].to_vec();
    let mut old_to_new: Vec<Option<u32>> = vec![None; parsed_keys.len()];
    let mut new_index = 0_u32;
    for (idx, header) in parsed_keys.iter().enumerate() {
        let key_name = String::from_utf8_lossy(&data[header.payload_range()]);
        if is_static_style_key(&key_name) {
            continue;
        }
        new_index += 1;
        old_to_new[idx] = Some(new_index);
        new_keys.extend_from_slice(&data[header.box_range()]);
    }
    new_keys[4..8].copy_from_slice(&new_index.to_be_bytes());

    let parsed_items = parse_boxes(data, items_box.payload_range())?;
    let mut new_items = Vec::new();
    for item in parsed_items {
        let old_idx = u32::from_be_bytes(*item.kind.as_bytes());
        if old_idx == 0 {
            continue;
        }
        if let Some(Some(mapped)) = old_to_new.get((old_idx - 1) as usize) {
            new_items.extend_from_slice(&make_box(
                FourCC::new(mapped.to_be_bytes()),
                &data[item.payload_range()],
            )?);
        }
    }

    let mut rebuilt = Vec::new();
    for child in children {
        match child.kind.as_bytes() {
            b"keys" => rebuilt.extend_from_slice(&wrap(b"keys", &new_keys)?),
            b"ilst" => rebuilt.extend_from_slice(&wrap(b"ilst", &new_items)?),
            _ => rebuilt.extend_from_slice(&data[child.box_range()]),
        }
    }
    wrap(b"meta", &rebuilt)
}

fn static_style_key_names(data: &[u8], meta: &BoxHeader) -> Result<Vec<String>> {
    let children = parse_boxes(data, meta.payload_range())?;
    let Some(keys_box) = children.iter().find(|b| b.kind == four(b"keys")) else {
        return Ok(Vec::new());
    };
    if keys_box.data_end < keys_box.data_start + 8 {
        return Ok(Vec::new());
    }
    let parsed_keys = parse_boxes(data, keys_box.data_start + 8..keys_box.data_end)?;
    let mut names = Vec::new();
    for header in parsed_keys {
        let key_name = String::from_utf8_lossy(&data[header.payload_range()]).into_owned();
        if is_static_style_key(&key_name) {
            names.push(key_name);
        }
    }
    Ok(names)
}

/// Inspect and extract all auxiliary video maps (`auxv`) and SmartStyle /
/// TextureStyle timed metadata tracks from a QuickTime Live Photo MOV.
pub fn extract_apple_live_style_movie(movie: &[u8]) -> Result<ExtractedLiveStyleMovie> {
    let top = parse_boxes(movie, 0..movie.len())?;
    let moov = box_child(&top, b"moov")?;
    let children = parse_boxes(movie, moov.payload_range())?;
    let static_style_keys = match children.iter().find(|b| b.kind == four(b"meta")) {
        Some(meta) => static_style_key_names(movie, meta)?,
        None => Vec::new(),
    };
    let mut primary_track_id = None;
    let mut aux_tracks = Vec::new();
    let mut metadata_tracks = Vec::new();
    for track in children.iter().filter(|b| b.kind == four(b"trak")) {
        let tkhd_children = parse_boxes(movie, track.payload_range())?;
        let tkhd = &movie[box_child(&tkhd_children, b"tkhd")?.payload_range()];
        let id = track_id(tkhd)?;
        let subtype = track_handler_subtype(movie, track)?;
        match &subtype {
            b"vide" => {
                if primary_track_id.is_none() {
                    primary_track_id = Some(id);
                }
            }
            b"auxv" => {
                let tag = track_tagc(movie, track)?.unwrap_or_default();
                let vmap_target = track_vmap_target(movie, track)?;
                let RawTrackSamples {
                    timescale,
                    deltas,
                    sample_entry,
                    samples,
                } = read_track_samples(movie, track)?;
                let (width, height) = if sample_entry.len() >= 36 {
                    // sample_entry includes 8-byte box header; width/height sit at body[24..28]
                    (u16_at(&sample_entry, 32)?, u16_at(&sample_entry, 34)?)
                } else {
                    (0, 0)
                };
                aux_tracks.push(ExtractedAuxTrack {
                    track_id: id,
                    vmap_target,
                    tag,
                    width,
                    height,
                    timescale,
                    deltas,
                    sample_entry,
                    samples,
                });
            }
            b"meta" => {
                let keys = track_mebx_keys(movie, track)?;
                if let Some(style_key) = keys
                    .into_iter()
                    .find(|k| k == SMART_STYLE_INFO_KEY || k == TEXTURE_STYLE_INFO_KEY)
                {
                    let RawTrackSamples {
                        timescale,
                        deltas,
                        samples: raw_samples,
                        ..
                    } = read_track_samples(movie, track)?;
                    let plists = raw_samples
                        .iter()
                        .map(|s| unwrap_boxed_metadata_sample(s))
                        .collect::<Result<Vec<_>>>()?;
                    metadata_tracks.push(ExtractedMetadataTrack {
                        track_id: id,
                        key: style_key,
                        timescale,
                        deltas,
                        plists,
                    });
                }
            }
            _ => {}
        }
    }
    let primary_track_id =
        primary_track_id.ok_or_else(|| invalid("movie has no primary video track"))?;
    Ok(ExtractedLiveStyleMovie {
        primary_track_id,
        static_style_keys,
        aux_tracks,
        metadata_tracks,
    })
}

/// Remove all Photographic Styles and Texture Styles static keys, timed metadata
/// tracks, and auxiliary video tracks from a Live Photo MOV while preserving
/// primary video, audio, `still-image-time`, and all original media chunk offsets.
pub fn strip_apple_live_style_tracks(movie: &[u8]) -> Result<Vec<u8>> {
    let top = parse_boxes(movie, 0..movie.len())?;
    let moov = box_child(&top, b"moov")?;
    let moov_at_end = moov.data_end == movie.len();
    let children = parse_boxes(movie, moov.payload_range())?;
    let mut new_moov_body = Vec::new();
    for atom in &children {
        if atom.kind == four(b"meta") {
            new_moov_body.extend_from_slice(&strip_static_style_metadata(movie, atom)?);
        } else if atom.kind == four(b"trak") {
            let subtype = track_handler_subtype(movie, atom)?;
            if &subtype == b"auxv" {
                if let Some(tag) = track_tagc(movie, atom)? {
                    if is_style_or_matte_aux_tag(&tag) {
                        continue;
                    }
                }
            } else if &subtype == b"meta" {
                let keys = track_mebx_keys(movie, atom)?;
                if keys
                    .iter()
                    .any(|k| k == SMART_STYLE_INFO_KEY || k == TEXTURE_STYLE_INFO_KEY)
                {
                    continue;
                }
            }
            new_moov_body.extend_from_slice(&movie[atom.box_range()]);
        } else {
            new_moov_body.extend_from_slice(&movie[atom.box_range()]);
        }
    }
    let new_moov = wrap(b"moov", &new_moov_body)?;
    if moov_at_end {
        Ok([&movie[..moov.box_start], &new_moov].concat())
    } else {
        let mut out = movie.to_vec();
        out[moov.box_start + 4..moov.box_start + 8].copy_from_slice(b"free");
        out.extend_from_slice(&new_moov);
        Ok(out)
    }
}

/// Splice selected auxiliary video and/or timed metadata tracks onto a base MOV
/// (typically a native iPhone Live Photo MOV) for single-variable ablations A–E.
///
/// Original primary video, audio, `still-image-time`, and all non-removed native
/// tracks retain their original compressed bytes and chunk offsets verbatim.
pub fn splice_apple_live_style_tracks(
    base_movie: &[u8],
    splice: &LiveStyleTrackSplice,
) -> Result<Vec<u8>> {
    let top = parse_boxes(base_movie, 0..base_movie.len())?;
    let moov = box_child(&top, b"moov")?;
    let moov_at_end = moov.data_end == base_movie.len();
    let children = parse_boxes(base_movie, moov.payload_range())?;
    let header = box_child(&children, b"mvhd")?;
    let mut mvhd = base_movie[header.payload_range()].to_vec();
    let next_id_at = mvhd
        .len()
        .checked_sub(4)
        .ok_or_else(|| invalid("truncated movie header"))?;
    let mut max_id = 0_u32;
    let mut main_tkhd = None;
    let mut main_id = 0_u32;
    let mut kept_children = Vec::new();
    for atom in &children {
        if atom.kind == four(b"trak") {
            let track_children = parse_boxes(base_movie, atom.payload_range())?;
            let tkhd = &base_movie[box_child(&track_children, b"tkhd")?.payload_range()];
            let id = track_id(tkhd)?;
            max_id = max_id.max(id);
            let subtype = track_handler_subtype(base_movie, atom)?;
            if &subtype == b"vide" && main_tkhd.is_none() {
                main_tkhd = Some(tkhd);
                main_id = id;
            }
            if &subtype == b"auxv" {
                if let Some(tag) = track_tagc(base_movie, atom)? {
                    if splice.remove_aux_tags.iter().any(|remove| remove == &tag) {
                        continue;
                    }
                }
            } else if &subtype == b"meta" {
                let keys = track_mebx_keys(base_movie, atom)?;
                if keys
                    .iter()
                    .any(|k| splice.remove_metadata_keys.iter().any(|remove| remove == k))
                {
                    continue;
                }
            }
            kept_children.push(atom);
        } else {
            kept_children.push(atom);
        }
    }
    let main_tkhd = main_tkhd.ok_or_else(|| invalid("base movie has no primary video track"))?;
    let overlay_start = if moov_at_end {
        u64::try_from(moov.box_start).map_err(|_| FormatError::overflow("MOV splice"))?
    } else {
        u64::try_from(base_movie.len()).map_err(|_| FormatError::overflow("MOV splice"))?
    };
    let mut next_id = max_id
        .checked_add(1)
        .ok_or_else(|| FormatError::overflow("MOV splice"))?;
    let mut payload = Vec::new();
    let mut added_tracks = Vec::new();

    for aux in &splice.add_aux_tracks {
        if aux.samples.is_empty()
            || aux.samples.len() != aux.deltas.len()
            || aux.sample_entry.is_empty()
            || aux.width == 0
            || aux.height == 0
        {
            return Err(invalid("invalid spliced auxiliary track"));
        }
        let offset = overlay_start + 8 + payload.len() as u64;
        let mut sizes = Vec::with_capacity(aux.samples.len());
        for sample in &aux.samples {
            sizes.push(count_usize(sample.len())?);
            payload.extend_from_slice(sample);
        }
        added_tracks.extend_from_slice(
            &DerivedTrack {
                header: main_tkhd,
                id: next_id,
                main_id,
                timescale: aux.timescale,
                canvas: Some([aux.width, aux.height]),
                tag: Some(&aux.tag),
                deltas: &aux.deltas,
            }
            .pack(&aux.sample_entry, &sizes, offset)?,
        );
        next_id = next_id
            .checked_add(1)
            .ok_or_else(|| FormatError::overflow("MOV splice"))?;
    }

    for meta_track in &splice.add_metadata_tracks {
        if meta_track.plists.is_empty() || meta_track.plists.len() != meta_track.deltas.len() {
            return Err(invalid("invalid spliced metadata track"));
        }
        let entry = metadata_sample_entry(&[(&meta_track.key, 0)])?;
        let offset = overlay_start + 8 + payload.len() as u64;
        let mut sizes = Vec::with_capacity(meta_track.plists.len());
        for plist in &meta_track.plists {
            if !plist.starts_with(b"bplist00") {
                return Err(invalid("spliced metadata payload is not bplist00"));
            }
            let size = count_usize(plist.len())?
                .checked_add(8)
                .ok_or_else(|| FormatError::overflow("MOV splice"))?;
            push32(&mut payload, size);
            push32(&mut payload, 1);
            payload.extend_from_slice(plist);
            sizes.push(size);
        }
        added_tracks.extend_from_slice(
            &DerivedTrack {
                header: main_tkhd,
                id: next_id,
                main_id,
                timescale: meta_track.timescale,
                canvas: None,
                tag: None,
                deltas: &meta_track.deltas,
            }
            .pack(&entry, &sizes, offset)?,
        );
        next_id = next_id
            .checked_add(1)
            .ok_or_else(|| FormatError::overflow("MOV splice"))?;
    }

    mvhd[next_id_at..].copy_from_slice(&next_id.to_be_bytes());
    let mut new_moov_body = Vec::new();
    for atom in kept_children {
        if atom.kind == four(b"mvhd") {
            new_moov_body.extend_from_slice(&wrap(b"mvhd", &mvhd)?);
        } else {
            new_moov_body.extend_from_slice(&base_movie[atom.box_range()]);
        }
    }
    new_moov_body.extend_from_slice(&added_tracks);
    let new_moov = wrap(b"moov", &new_moov_body)?;
    let overlay = if payload.is_empty() {
        Vec::new()
    } else {
        let box_bytes = wrap(b"mdat", &payload)?;
        if box_bytes.len() != payload.len() + 8 {
            return Err(invalid("unexpected extended overlay header"));
        }
        box_bytes
    };
    if moov_at_end {
        Ok([&base_movie[..moov.box_start], overlay.as_slice(), &new_moov].concat())
    } else {
        let mut out = base_movie.to_vec();
        out[moov.box_start + 4..moov.box_start + 8].copy_from_slice(b"free");
        out.extend_from_slice(&overlay);
        out.extend_from_slice(&new_moov);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_style_movie::{
        add_apple_live_style_tracks_with_options, auxiliary_hvc1_sample_entry,
        AppleLiveStyleAuxTrack, AppleLiveStyleControls, AppleLiveStyleFrames,
        AppleLiveStyleMovieOptions, SMART_STYLE_LINEAR_THUMBNAIL_TAG,
    };

    fn minimal_canonical_mov(moov_at_end: bool) -> Vec<u8> {
        let ftyp = wrap(b"ftyp", b"qt  \0\0\0\0qt  ").unwrap();
        let primary_payload = b"primary-video-frame-bytes-0123456789";
        let mdat = wrap(b"mdat", primary_payload).unwrap();
        let sample_offset = if moov_at_end {
            (ftyp.len() + 8) as u32
        } else {
            // Will be updated after computing moov size; use a placeholder and rebuild.
            0
        };
        let build_moov = |offset: u32| {
            let mut mvhd = vec![0u8; 100];
            mvhd[12..16].copy_from_slice(&600u32.to_be_bytes());
            mvhd[16..20].copy_from_slice(&40u32.to_be_bytes());
            mvhd[96..100].copy_from_slice(&2u32.to_be_bytes());

            let mut tkhd = vec![0u8; 84];
            tkhd[3] = 15;
            tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
            tkhd[20..24].copy_from_slice(&40u32.to_be_bytes());
            tkhd[76..80].copy_from_slice(&(128u32 << 16).to_be_bytes());
            tkhd[80..84].copy_from_slice(&(96u32 << 16).to_be_bytes());

            let mut mdhd = vec![0u8; 24];
            mdhd[12..16].copy_from_slice(&600u32.to_be_bytes());
            mdhd[16..20].copy_from_slice(&40u32.to_be_bytes());

            let hdlr = crate::apple_style_movie::handler(b"mhlr", b"vide", b"Video").unwrap();
            let entry = auxiliary_hvc1_sample_entry(128, 96, b"fakehvcc", None, None).unwrap();
            let mut stsd = vec![0u8; 8];
            stsd[4..8].copy_from_slice(&1u32.to_be_bytes());
            stsd.extend_from_slice(&entry);
            let mut stts = vec![0u8; 16];
            stts[4..8].copy_from_slice(&1u32.to_be_bytes());
            stts[8..12].copy_from_slice(&2u32.to_be_bytes());
            stts[12..16].copy_from_slice(&20u32.to_be_bytes());
            let mut stsc = vec![0u8; 20];
            stsc[4..8].copy_from_slice(&1u32.to_be_bytes());
            stsc[8..12].copy_from_slice(&1u32.to_be_bytes());
            stsc[12..16].copy_from_slice(&2u32.to_be_bytes());
            stsc[16..20].copy_from_slice(&1u32.to_be_bytes());
            let mut stsz = vec![0u8; 20];
            stsz[8..12].copy_from_slice(&2u32.to_be_bytes());
            stsz[12..16].copy_from_slice(&18u32.to_be_bytes());
            stsz[16..20].copy_from_slice(&18u32.to_be_bytes());
            let mut stco = vec![0u8; 12];
            stco[4..8].copy_from_slice(&1u32.to_be_bytes());
            stco[8..12].copy_from_slice(&offset.to_be_bytes());
            let mut stbl = Vec::new();
            stbl.extend_from_slice(&wrap(b"stsd", &stsd).unwrap());
            stbl.extend_from_slice(&wrap(b"stts", &stts).unwrap());
            stbl.extend_from_slice(&wrap(b"stsc", &stsc).unwrap());
            stbl.extend_from_slice(&wrap(b"stsz", &stsz).unwrap());
            stbl.extend_from_slice(&wrap(b"stco", &stco).unwrap());
            let minf = wrap(b"minf", &wrap(b"stbl", &stbl).unwrap()).unwrap();
            let mut mdia = wrap(b"mdhd", &mdhd).unwrap();
            mdia.extend_from_slice(&hdlr);
            mdia.extend_from_slice(&minf);
            let mut trak = wrap(b"tkhd", &tkhd).unwrap();
            trak.extend_from_slice(&wrap(b"mdia", &mdia).unwrap());

            let mut keys = vec![0u8; 8];
            keys[4..8].copy_from_slice(&1u32.to_be_bytes());
            keys.extend_from_slice(
                &wrap(b"mdta", b"com.apple.quicktime.content.identifier").unwrap(),
            );
            let mut data_val = 1u32.to_be_bytes().to_vec();
            data_val.extend_from_slice(&[0; 4]);
            data_val.extend_from_slice(b"UUID-1234");
            let ilst = make_box(
                FourCC::new(1u32.to_be_bytes()),
                &wrap(b"data", &data_val).unwrap(),
            )
            .unwrap();
            let mut meta_body = wrap(b"keys", &keys).unwrap();
            meta_body.extend_from_slice(&wrap(b"ilst", &ilst).unwrap());

            let mut moov_body = wrap(b"mvhd", &mvhd).unwrap();
            moov_body.extend_from_slice(&wrap(b"trak", &trak).unwrap());
            moov_body.extend_from_slice(&wrap(b"meta", &meta_body).unwrap());
            wrap(b"moov", &moov_body).unwrap()
        };
        if moov_at_end {
            let moov = build_moov(sample_offset);
            [ftyp, mdat, moov].concat()
        } else {
            let probe = build_moov(0);
            let moov = build_moov((ftyp.len() + probe.len() + 8) as u32);
            [ftyp, moov, mdat].concat()
        }
    }

    #[test]
    fn strip_and_splice_preserve_primary_media_and_replace_selected_tracks() {
        for moov_at_end in [true, false] {
            let base = minimal_canonical_mov(moov_at_end);
            let person_entry =
                auxiliary_hvc1_sample_entry(64, 48, b"personhvcc", None, None).unwrap();
            let person_samples = vec![b"p0".to_vec(), b"p1".to_vec()];
            let thumb_samples = vec![b"t0".to_vec(), b"t1".to_vec()];
            let style_plists = vec![b"bplist00style0".to_vec(), b"bplist00style1".to_vec()];
            let styled = add_apple_live_style_tracks_with_options(
                &base,
                &AppleLiveStyleMovieOptions {
                    frames: AppleLiveStyleFrames {
                        track_id: 1,
                        timescale: 600,
                        boundaries: &[0, 20, 40],
                        width: 64,
                        height: 48,
                        hvcc: b"thumbhvcc",
                        thumbnail_samples: &thumb_samples,
                        style_properties: &style_plists,
                        texture_properties: b"bplist00tex",
                        aac: &[],
                    },
                    per_frame_texture_properties: &[],
                    extra_auxiliary_tracks: &[AppleLiveStyleAuxTrack {
                        tag: "com.apple.quicktime.video-map.portrait-effects-matte",
                        width: 64,
                        height: 48,
                        boundaries: &[0, 20, 40],
                        sample_entry: &person_entry,
                        samples: &person_samples,
                    }],
                    controls: AppleLiveStyleControls::default(),
                },
            )
            .unwrap();

            let extracted = extract_apple_live_style_movie(&styled).unwrap();
            assert_eq!(extracted.primary_track_id, 1);
            assert_eq!(extracted.static_style_keys.len(), 10);
            assert_eq!(extracted.aux_tracks.len(), 2);
            assert_eq!(extracted.metadata_tracks.len(), 2);
            assert_eq!(extracted.aux_tracks[0].samples, thumb_samples);
            assert_eq!(extracted.aux_tracks[1].samples, person_samples);

            // Strip removes all style/matte tracks and static style keys, preserving content.identifier.
            let stripped = strip_apple_live_style_tracks(&styled).unwrap();
            let after_strip = extract_apple_live_style_movie(&stripped).unwrap();
            assert!(after_strip.static_style_keys.is_empty());
            assert!(after_strip.aux_tracks.is_empty());
            assert!(after_strip.metadata_tracks.is_empty());

            // Splice replaces only the Linear Thumbnail track while keeping the person matte intact.
            let mut alt_thumb = extracted.aux_tracks[0].clone();
            alt_thumb.samples = vec![b"ALT_T0".to_vec(), b"ALT_T1".to_vec()];
            let spliced = splice_apple_live_style_tracks(
                &styled,
                &LiveStyleTrackSplice {
                    remove_aux_tags: vec![SMART_STYLE_LINEAR_THUMBNAIL_TAG.to_owned()],
                    remove_metadata_keys: Vec::new(),
                    add_aux_tracks: vec![alt_thumb],
                    add_metadata_tracks: Vec::new(),
                },
            )
            .unwrap();
            let after_splice = extract_apple_live_style_movie(&spliced).unwrap();
            let thumb_after = after_splice
                .aux_tracks
                .iter()
                .find(|t| t.tag == SMART_STYLE_LINEAR_THUMBNAIL_TAG)
                .unwrap();
            assert_eq!(
                thumb_after.samples,
                vec![b"ALT_T0".to_vec(), b"ALT_T1".to_vec()]
            );
            let person_after = after_splice
                .aux_tracks
                .iter()
                .find(|t| t.tag.contains("portrait-effects-matte"))
                .unwrap();
            assert_eq!(person_after.samples, person_samples);
        }
    }
}
