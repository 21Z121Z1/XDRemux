//! P0 Paired Live Photo Styles benchmark primitives: lossless stripping of
//! native styles resources, single-variable ablation splicing (A–F), and
//! structured MOV styles/GTC/auxiliary-track inspection.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use xdremux_engine::{parse_binary_plist, patch_smartstyle_plist_keys, PlistValue};
use xdremux_motion_photo::{
    extract_apple_live_style_movie, is_semantic_matte_aux_tag, splice_apple_live_style_tracks,
    strip_apple_live_style_tracks, ExtractedMetadataTrack, LiveStyleTrackSplice,
    SMART_STYLE_INFO_KEY, SMART_STYLE_LINEAR_THUMBNAIL_TAG, TEXTURE_STYLE_INFO_KEY,
};

use crate::{AtomicFilePublisher, Result, RuntimeError};

const CONTEXT: &str = "Live Photo Styles benchmark";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LiveStyleAblation {
    /// A: Replace only the Linear Thumbnail auxiliary track.
    LinearThumbnail,
    /// B: Replace only Key 3 (Global Tone Curve) inside `smartstyle-info`.
    GlobalToneCurveKey3,
    /// C: Replace Key 4 + Key h together with the matching Linear Thumbnail track.
    ExposureAndThumbnail,
    /// D: Replace Person, Skin, and Sky semantic matte auxiliary tracks.
    SemanticMattes,
    /// E: Replace the `texturestyle-info` timed metadata track.
    TextureMetadata,
    /// F: Full candidate movie (all generated resources).
    FullCandidate,
}

impl LiveStyleAblation {
    pub fn parse(raw: &str) -> std::result::Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a" | "linear-thumbnail" | "thumbnail" => Ok(Self::LinearThumbnail),
            "b" | "key3" | "gtc" | "global-tone-curve" => Ok(Self::GlobalToneCurveKey3),
            "c" | "key4-h-thumbnail" | "exposure" | "exposure-and-thumbnail" => {
                Ok(Self::ExposureAndThumbnail)
            }
            "d" | "mattes" | "semantic-mattes" => Ok(Self::SemanticMattes),
            "e" | "texture" | "texture-metadata" => Ok(Self::TextureMetadata),
            "f" | "full" | "full-candidate" => Ok(Self::FullCandidate),
            other => Err(format!(
                "unknown ablation '{other}'; expected A/linear-thumbnail, B/key3, C/exposure, D/mattes, E/texture, or F/full"
            )),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::LinearThumbnail => "A",
            Self::GlobalToneCurveKey3 => "B",
            Self::ExposureAndThumbnail => "C",
            Self::SemanticMattes => "D",
            Self::TextureMetadata => "E",
            Self::FullCandidate => "F",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveStyleStripReceipt {
    pub still: Option<PathBuf>,
    pub movie: PathBuf,
    pub removed_static_keys: usize,
    pub removed_aux_tracks: usize,
    pub removed_metadata_tracks: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveStyleSpliceReceipt {
    pub ablation: LiveStyleAblation,
    pub ablation_code: &'static str,
    pub output: PathBuf,
    pub replaced_aux_tags: Vec<String>,
    pub replaced_metadata_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuxTrackSummary {
    pub track_id: u32,
    pub tag: String,
    pub width: u16,
    pub height: u16,
    pub sample_count: usize,
    pub timescale: u32,
    pub vmap_target: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveStyleMovieReport {
    pub primary_track_id: u32,
    pub static_style_keys: Vec<String>,
    pub aux_tracks: Vec<AuxTrackSummary>,
    pub smartstyle_frame_count: usize,
    pub smartstyle_key_sets: BTreeMap<String, usize>,
    pub distinct_key3_count: usize,
    pub distinct_key4_count: usize,
    pub distinct_key_h_count: usize,
    pub key4_range: Option<[f64; 2]>,
    pub key_h_range: Option<[f64; 2]>,
    pub key1_byte_lengths: Vec<usize>,
    pub key3_terminal_distinct_frames: usize,
    pub texture_frame_count: usize,
    pub texture_frames_with_people: usize,
}

fn resolve_pair_paths(input: &Path) -> Result<(Option<PathBuf>, PathBuf)> {
    if input.is_dir() {
        let mut heic = None;
        let mut mov = None;
        for entry in fs::read_dir(input).map_err(|e| RuntimeError::external(CONTEXT, e))? {
            let path = entry
                .map_err(|e| RuntimeError::external(CONTEXT, e))?
                .path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            match ext.as_deref() {
                Some("heic" | "heif") if heic.is_none() => heic = Some(path),
                Some("mov") if mov.is_none() => mov = Some(path),
                _ => {}
            }
        }
        let mov = mov.ok_or_else(|| {
            RuntimeError::new(CONTEXT, format!("no .mov found in {}", input.display()))
        })?;
        return Ok((heic, mov));
    }
    let ext = input
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("mov") => Ok((None, input.to_path_buf())),
        Some("heic" | "heif") => {
            let mov = input.with_extension("mov");
            if !mov.is_file() {
                return Err(RuntimeError::new(
                    CONTEXT,
                    format!("companion .mov not found next to {}", input.display()),
                ));
            }
            Ok((Some(input.to_path_buf()), mov))
        }
        _ => Err(RuntimeError::new(
            CONTEXT,
            format!("unsupported Live Photo input: {}", input.display()),
        )),
    }
}

/// Strip Apple Photographic Styles, Texture Styles, Linear Thumbnail, Delta Map,
/// and semantic matte resources from a Live Photo (`.pvt`, `.heic`+`.mov`, or
/// standalone `.mov`) into `output_dir`, leaving the source completely untouched.
pub fn strip_live_photo_styles(input: &Path, output_dir: &Path) -> Result<LiveStyleStripReceipt> {
    let (still_in, mov_in) = resolve_pair_paths(input)?;
    fs::create_dir_all(output_dir).map_err(|e| RuntimeError::external(CONTEXT, e))?;

    let mov_bytes = fs::read(&mov_in).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let before = extract_apple_live_style_movie(&mov_bytes)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let stripped_mov = strip_apple_live_style_tracks(&mov_bytes)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let mov_name = mov_in
        .file_name()
        .ok_or_else(|| RuntimeError::new(CONTEXT, "invalid movie filename"))?;
    let mov_out = output_dir.join(mov_name);
    let mov_out = AtomicFilePublisher::new(mov_out).publish_bytes(stripped_mov)?;

    let still_out = if let Some(still_path) = still_in {
        let still_bytes = fs::read(&still_path).map_err(|e| RuntimeError::external(CONTEXT, e))?;
        let stripped_still = xdremux_heif::strip_apple_styles_still_heif(&still_bytes)
            .map_err(|e| RuntimeError::external(CONTEXT, e))?;
        let still_name = still_path
            .file_name()
            .ok_or_else(|| RuntimeError::new(CONTEXT, "invalid still filename"))?;
        let out = output_dir.join(still_name);
        Some(AtomicFilePublisher::new(out).publish_bytes(stripped_still)?)
    } else {
        None
    };

    Ok(LiveStyleStripReceipt {
        still: still_out,
        movie: mov_out,
        removed_static_keys: before.static_style_keys.len(),
        removed_aux_tracks: before.aux_tracks.len(),
        removed_metadata_tracks: before.metadata_tracks.len(),
    })
}

fn find_metadata_track<'a>(
    extracted: &'a xdremux_motion_photo::ExtractedLiveStyleMovie,
    key: &str,
) -> Result<&'a ExtractedMetadataTrack> {
    extracted
        .metadata_tracks
        .iter()
        .find(|track| track.key == key)
        .ok_or_else(|| RuntimeError::new(CONTEXT, format!("movie lacks '{key}' timed metadata")))
}

fn splice_plist_keys_track(
    native_track: &ExtractedMetadataTrack,
    candidate_track: &ExtractedMetadataTrack,
    keys: &[&str],
) -> Result<ExtractedMetadataTrack> {
    if native_track.plists.len() != candidate_track.plists.len() {
        return Err(RuntimeError::new(
            CONTEXT,
            format!(
                "frame count mismatch for '{}': native has {}, candidate has {}",
                native_track.key,
                native_track.plists.len(),
                candidate_track.plists.len()
            ),
        ));
    }
    let mut patched = Vec::with_capacity(native_track.plists.len());
    for (native_plist, candidate_plist) in native_track
        .plists
        .iter()
        .zip(candidate_track.plists.iter())
    {
        patched.push(
            patch_smartstyle_plist_keys(native_plist, candidate_plist, keys)
                .map_err(|e| RuntimeError::external(CONTEXT, e))?,
        );
    }
    Ok(ExtractedMetadataTrack {
        track_id: native_track.track_id,
        key: native_track.key.clone(),
        timescale: native_track.timescale,
        deltas: native_track.deltas.clone(),
        plists: patched,
    })
}

/// Produce a single-variable ablation MOV by replacing only the resource(s)
/// selected by `ablation` from `candidate_mov` into `native_mov`.
pub fn splice_live_photo_ablation(
    native_mov: &Path,
    candidate_mov: &Path,
    ablation: LiveStyleAblation,
    output: &Path,
) -> Result<LiveStyleSpliceReceipt> {
    let native_bytes = fs::read(native_mov).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let candidate_bytes =
        fs::read(candidate_mov).map_err(|e| RuntimeError::external(CONTEXT, e))?;

    if ablation == LiveStyleAblation::FullCandidate {
        let published =
            AtomicFilePublisher::new(output.to_path_buf()).publish_bytes(candidate_bytes)?;
        return Ok(LiveStyleSpliceReceipt {
            ablation,
            ablation_code: ablation.code(),
            output: published,
            replaced_aux_tags: vec!["*".to_owned()],
            replaced_metadata_keys: vec!["*".to_owned()],
        });
    }

    let native = extract_apple_live_style_movie(&native_bytes)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let candidate = extract_apple_live_style_movie(&candidate_bytes)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;

    let mut splice = LiveStyleTrackSplice::default();
    match ablation {
        LiveStyleAblation::LinearThumbnail => {
            let thumb = candidate
                .aux_tracks
                .iter()
                .find(|t| t.tag == SMART_STYLE_LINEAR_THUMBNAIL_TAG)
                .ok_or_else(|| {
                    RuntimeError::new(CONTEXT, "candidate lacks Linear Thumbnail track")
                })?;
            splice
                .remove_aux_tags
                .push(SMART_STYLE_LINEAR_THUMBNAIL_TAG.to_owned());
            splice.add_aux_tracks.push(thumb.clone());
        }
        LiveStyleAblation::GlobalToneCurveKey3 => {
            let native_style = find_metadata_track(&native, SMART_STYLE_INFO_KEY)?;
            let cand_style = find_metadata_track(&candidate, SMART_STYLE_INFO_KEY)?;
            let patched = splice_plist_keys_track(native_style, cand_style, &["3"])?;
            splice
                .remove_metadata_keys
                .push(SMART_STYLE_INFO_KEY.to_owned());
            splice.add_metadata_tracks.push(patched);
        }
        LiveStyleAblation::ExposureAndThumbnail => {
            let thumb = candidate
                .aux_tracks
                .iter()
                .find(|t| t.tag == SMART_STYLE_LINEAR_THUMBNAIL_TAG)
                .ok_or_else(|| {
                    RuntimeError::new(CONTEXT, "candidate lacks Linear Thumbnail track")
                })?;
            let native_style = find_metadata_track(&native, SMART_STYLE_INFO_KEY)?;
            let cand_style = find_metadata_track(&candidate, SMART_STYLE_INFO_KEY)?;
            let patched = splice_plist_keys_track(native_style, cand_style, &["4", "h"])?;
            splice
                .remove_aux_tags
                .push(SMART_STYLE_LINEAR_THUMBNAIL_TAG.to_owned());
            splice.add_aux_tracks.push(thumb.clone());
            splice
                .remove_metadata_keys
                .push(SMART_STYLE_INFO_KEY.to_owned());
            splice.add_metadata_tracks.push(patched);
        }
        LiveStyleAblation::SemanticMattes => {
            for track in &native.aux_tracks {
                if is_semantic_matte_aux_tag(&track.tag) {
                    splice.remove_aux_tags.push(track.tag.clone());
                }
            }
            for track in &candidate.aux_tracks {
                if is_semantic_matte_aux_tag(&track.tag) {
                    splice.add_aux_tracks.push(track.clone());
                }
            }
            if splice.add_aux_tracks.is_empty() {
                return Err(RuntimeError::new(
                    CONTEXT,
                    "candidate has no semantic matte auxiliary tracks",
                ));
            }
        }
        LiveStyleAblation::TextureMetadata => {
            let cand_tex = find_metadata_track(&candidate, TEXTURE_STYLE_INFO_KEY)?;
            splice
                .remove_metadata_keys
                .push(TEXTURE_STYLE_INFO_KEY.to_owned());
            splice.add_metadata_tracks.push(cand_tex.clone());
        }
        LiveStyleAblation::FullCandidate => unreachable!(),
    }

    let replaced_aux_tags = splice
        .add_aux_tracks
        .iter()
        .map(|t| t.tag.clone())
        .collect();
    let replaced_metadata_keys = splice
        .add_metadata_tracks
        .iter()
        .map(|t| t.key.clone())
        .collect();

    let spliced = splice_apple_live_style_tracks(&native_bytes, &splice)
        .map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let published = AtomicFilePublisher::new(output.to_path_buf()).publish_bytes(spliced)?;
    Ok(LiveStyleSpliceReceipt {
        ablation,
        ablation_code: ablation.code(),
        output: published,
        replaced_aux_tags,
        replaced_metadata_keys,
    })
}

/// Inspect a Live Photo MOV's SmartStyle, TextureStyle, and auxiliary video
/// tracks for Layer-1 metadata evaluation.
pub fn inspect_live_style_movie(mov_path: &Path) -> Result<LiveStyleMovieReport> {
    let bytes = fs::read(mov_path).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let extracted =
        extract_apple_live_style_movie(&bytes).map_err(|e| RuntimeError::external(CONTEXT, e))?;

    let aux_tracks = extracted
        .aux_tracks
        .iter()
        .map(|t| AuxTrackSummary {
            track_id: t.track_id,
            tag: t.tag.clone(),
            width: t.width,
            height: t.height,
            sample_count: t.samples.len(),
            timescale: t.timescale,
            vmap_target: t.vmap_target,
        })
        .collect();

    let mut smartstyle_frame_count = 0usize;
    let mut smartstyle_key_sets: BTreeMap<String, usize> = BTreeMap::new();
    let mut distinct_key3: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut distinct_key4: BTreeSet<u64> = BTreeSet::new();
    let mut distinct_key_h: BTreeSet<u64> = BTreeSet::new();
    let mut key4_min = f64::INFINITY;
    let mut key4_max = f64::NEG_INFINITY;
    let mut key_h_min = f64::INFINITY;
    let mut key_h_max = f64::NEG_INFINITY;
    let mut key1_lengths: BTreeSet<usize> = BTreeSet::new();
    let mut key3_terminal_distinct_frames = 0usize;

    if let Some(style_track) = extracted
        .metadata_tracks
        .iter()
        .find(|t| t.key == SMART_STYLE_INFO_KEY)
    {
        smartstyle_frame_count = style_track.plists.len();
        for raw in &style_track.plists {
            let PlistValue::Dictionary(dict) =
                parse_binary_plist(raw).map_err(|e| RuntimeError::external(CONTEXT, e))?
            else {
                return Err(RuntimeError::new(
                    CONTEXT,
                    "smartstyle-info sample is not a dictionary",
                ));
            };
            let key_sig = dict.keys().cloned().collect::<Vec<_>>().join(" ");
            *smartstyle_key_sets.entry(key_sig).or_insert(0) += 1;
            if let Some(PlistValue::Data(k1)) = dict.get("1") {
                key1_lengths.insert(k1.len());
            }
            if let Some(PlistValue::Data(k3)) = dict.get("3") {
                distinct_key3.insert(k3.clone());
                if k3.len() == 516 {
                    let prev = u16::from_le_bytes([k3[512], k3[513]]);
                    let last = u16::from_le_bytes([k3[514], k3[515]]);
                    if prev != last {
                        key3_terminal_distinct_frames += 1;
                    }
                }
            }
            if let Some(PlistValue::Real(k4)) = dict.get("4") {
                distinct_key4.insert(k4.to_bits());
                key4_min = key4_min.min(*k4);
                key4_max = key4_max.max(*k4);
            }
            if let Some(PlistValue::Real(kh)) = dict.get("h") {
                distinct_key_h.insert(kh.to_bits());
                key_h_min = key_h_min.min(*kh);
                key_h_max = key_h_max.max(*kh);
            }
        }
    }

    let mut texture_frame_count = 0usize;
    let mut texture_frames_with_people = 0usize;
    if let Some(tex_track) = extracted
        .metadata_tracks
        .iter()
        .find(|t| t.key == TEXTURE_STYLE_INFO_KEY)
    {
        texture_frame_count = tex_track.plists.len();
        for raw in &tex_track.plists {
            if let Ok(PlistValue::Dictionary(dict)) = parse_binary_plist(raw) {
                let has_people = matches!(
                    dict.get("TextureStyleFaceAttitudeMetadata"),
                    Some(PlistValue::Array(arr)) if !arr.is_empty()
                ) || dict.contains_key("TextureStylePersonInputDataArray");
                if has_people {
                    texture_frames_with_people += 1;
                }
            }
        }
    }

    Ok(LiveStyleMovieReport {
        primary_track_id: extracted.primary_track_id,
        static_style_keys: extracted.static_style_keys,
        aux_tracks,
        smartstyle_frame_count,
        smartstyle_key_sets,
        distinct_key3_count: distinct_key3.len(),
        distinct_key4_count: distinct_key4.len(),
        distinct_key_h_count: distinct_key_h.len(),
        key4_range: key4_min.is_finite().then_some([key4_min, key4_max]),
        key_h_range: key_h_min.is_finite().then_some([key_h_min, key_h_max]),
        key1_byte_lengths: key1_lengths.into_iter().collect(),
        key3_terminal_distinct_frames,
        texture_frame_count,
        texture_frames_with_people,
    })
}
