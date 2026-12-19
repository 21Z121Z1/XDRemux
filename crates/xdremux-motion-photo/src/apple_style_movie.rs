//! XDRemux's derived Apple Styles overlay on a canonical Live Photo MOV.
use xdremux_format::isobmff::{make_box, parse_boxes, BoxHeader};
use xdremux_format::{FormatError, FourCC};

type Result<T> = std::result::Result<T, FormatError>;
const CONTEXT: &str = "Live Photo Styles MOV";
pub const SMART_STYLE_LINEAR_THUMBNAIL_TAG: &str =
    "com.apple.quicktime.video-map.smart-style-linear-thumbnail";
pub const SMART_STYLE_DELTA_MAP_TAG: &str = "com.apple.quicktime.video-map.smart-style-delta-map";
pub const PERSON_MATTE_VIDEO_TAG: &str = "com.apple.quicktime.video-map.person";
pub const SKIN_MATTE_VIDEO_TAG: &str = "com.apple.quicktime.video-map.skin";
pub const SKY_MATTE_VIDEO_TAG: &str = "com.apple.quicktime.video-map.sky";
pub const SMART_STYLE_INFO_KEY: &str = "com.apple.quicktime.smartstyle-info";
pub const TEXTURE_STYLE_INFO_KEY: &str = "com.apple.quicktime.texturestyle-info";

const THUMBNAIL_NAME: &str = SMART_STYLE_LINEAR_THUMBNAIL_TAG;
const STYLE_NAME: &str = SMART_STYLE_INFO_KEY;
const TEXTURE_NAME: &str = TEXTURE_STYLE_INFO_KEY;

pub struct AppleLiveStyleFrames<'a> {
    pub track_id: u32,
    pub timescale: u32,
    /// The display-order timestamps, followed by the exclusive end time.
    pub boundaries: &'a [u64],
    pub width: u16,
    pub height: u16,
    pub hvcc: &'a [u8],
    pub thumbnail_samples: &'a [Vec<u8>],
    pub style_properties: &'a [Vec<u8>],
    pub texture_properties: &'a [u8],
    pub aac: &'a [AppleLiveStyleAac],
}

/// An additional auxiliary video (`auxv` / `vmap`) track linked to the primary
/// video track (for example semantic mattes or a Style Delta Map).
pub struct AppleLiveStyleAuxTrack<'a> {
    pub tag: &'a str,
    pub width: u16,
    pub height: u16,
    /// Display-order timestamps in `timescale`, followed by the exclusive end time.
    pub boundaries: &'a [u64],
    /// Complete `stsd` sample entry box (e.g. `hvc1` built with [`auxiliary_hvc1_sample_entry`]).
    pub sample_entry: &'a [u8],
    pub samples: &'a [Vec<u8>],
}

/// Top-level `moov/meta` SmartStyle and TextureStyle control values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppleLiveStyleControls {
    pub bypassed: bool,
    pub cast: u64,
    pub tone: f32,
    pub color: f32,
    pub intensity: f32,
    pub texture_preset: u64,
    pub texture_intensity: f32,
    pub texture_grain: f32,
}

impl Default for AppleLiveStyleControls {
    fn default() -> Self {
        Self {
            bypassed: true,
            cast: 1,
            tone: 0.0,
            color: 0.0,
            intensity: 1.0,
            texture_preset: 1,
            texture_intensity: 1.0,
            texture_grain: 0.0,
        }
    }
}

pub struct AppleLiveStyleMovieOptions<'a> {
    pub frames: AppleLiveStyleFrames<'a>,
    /// Optional per-frame `texturestyle-info` binary plists (one per display frame).
    /// When empty, `frames.texture_properties` is reused for every frame.
    pub per_frame_texture_properties: &'a [Vec<u8>],
    pub extra_auxiliary_tracks: &'a [AppleLiveStyleAuxTrack<'a>],
    pub controls: AppleLiveStyleControls,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleLiveStyleAac {
    pub track_id: u32,
    pub frames_per_packet: u32,
    pub channel_count: u32,
}

pub(super) fn invalid(detail: impl Into<String>) -> FormatError {
    FormatError::invalid(CONTEXT, detail)
}

pub(super) fn four(name: &[u8; 4]) -> FourCC {
    FourCC::new(*name)
}
pub(super) fn wrap(name: &[u8; 4], data: &[u8]) -> Result<Vec<u8>> {
    make_box(four(name), data)
}
pub(super) fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| invalid("truncated integer"))?;
    Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
}
pub(super) fn count_usize(size: usize) -> Result<u32> {
    u32::try_from(size).map_err(|_| FormatError::overflow(CONTEXT))
}
pub(super) fn push32(data: &mut Vec<u8>, value: u32) {
    data.extend_from_slice(&value.to_be_bytes());
}
pub(super) fn box_child<'a>(boxes: &'a [BoxHeader], kind: &[u8; 4]) -> Result<&'a BoxHeader> {
    let mut found = boxes.iter().filter(|header| header.kind == four(kind));
    let first = found
        .next()
        .ok_or_else(|| invalid(format!("missing {:?} box", four(kind))))?;
    if found.next().is_some() {
        return Err(invalid("duplicate movie box"));
    }
    Ok(first)
}

pub(super) fn track_id(data: &[u8]) -> Result<u32> {
    match data.first() {
        Some(0) => u32_at(data, 12),
        Some(1) => u32_at(data, 20),
        _ => Err(invalid("unsupported track header version")),
    }
}

pub(super) fn handler(component: &[u8; 4], subtype: &[u8; 4], label: &[u8]) -> Result<Vec<u8>> {
    let mut data = vec![0; 4];
    data.extend_from_slice(component);
    data.extend_from_slice(subtype);
    data.extend_from_slice(b"appl");
    data.extend_from_slice(&[0; 8]);
    data.push(label.len() as u8);
    data.extend_from_slice(label);
    wrap(b"hdlr", &data)
}

fn table(kind: &[u8; 4], words: impl IntoIterator<Item = u32>) -> Result<Vec<u8>> {
    let mut data = vec![0; 4];
    for value in words {
        push32(&mut data, value);
    }
    wrap(kind, &data)
}

pub(super) fn time_to_sample(deltas: &[u32]) -> Result<Vec<u8>> {
    let groups = deltas.chunk_by(|a, b| a == b);
    let mut stts = vec![0; 4];
    push32(&mut stts, count_usize(groups.clone().count())?);
    for group in groups {
        push32(&mut stts, count_usize(group.len())?);
        push32(&mut stts, group[0]);
    }
    wrap(b"stts", &stts)
}

fn sample_tables(entry: &[u8], deltas: &[u32], sizes: &[u32], offset: u64) -> Result<Vec<u8>> {
    let mut stsd = vec![0; 4];
    push32(&mut stsd, 1);
    stsd.extend_from_slice(entry);
    let mut result = wrap(b"stsd", &stsd)?;
    result.extend_from_slice(&time_to_sample(deltas)?);
    let size_count = count_usize(sizes.len())?;
    result.extend_from_slice(&table(b"stsc", [1, 1, size_count, 1])?);
    result.extend_from_slice(&table(
        b"stsz",
        [0, size_count].into_iter().chain(sizes.iter().copied()),
    )?);
    if let Ok(offset) = u32::try_from(offset) {
        result.extend_from_slice(&table(b"stco", [1, offset])?);
    } else {
        let mut co64 = vec![0; 4];
        push32(&mut co64, 1);
        co64.extend_from_slice(&offset.to_be_bytes());
        result.extend_from_slice(&wrap(b"co64", &co64)?);
    }
    wrap(b"stbl", &result)
}

/// Build an `hvc1` QuickTime auxiliary video sample entry box.
///
/// `nclc` specifies `(primaries, transfer, matrix)` for the `colr` atom when
/// present. `logs` specifies an optional `logs` transfer identifier (such as
/// `"com.apple.rec2020.apple-log"`).
pub fn auxiliary_hvc1_sample_entry(
    width: u16,
    height: u16,
    hvcc: &[u8],
    nclc: Option<(u16, u16, u16)>,
    logs: Option<&str>,
) -> Result<Vec<u8>> {
    if width == 0 || height == 0 || hvcc.is_empty() {
        return Err(invalid(
            "auxiliary sample entry requires dimensions and hvcC",
        ));
    }
    let mut entry = vec![0; 78];
    entry[7] = 1;
    entry[24..26].copy_from_slice(&width.to_be_bytes());
    entry[26..28].copy_from_slice(&height.to_be_bytes());
    entry[28..36].copy_from_slice(&[0, 72, 0, 0, 0, 72, 0, 0]);
    entry[41] = 1;
    entry[74..78].copy_from_slice(&[0, 24, 255, 255]);
    entry.extend_from_slice(&wrap(b"hvcC", hvcc)?);
    if let Some((primaries, transfer, matrix)) = nclc {
        let mut colr = b"nclc".to_vec();
        colr.extend_from_slice(&primaries.to_be_bytes());
        colr.extend_from_slice(&transfer.to_be_bytes());
        colr.extend_from_slice(&matrix.to_be_bytes());
        entry.extend_from_slice(&wrap(b"colr", &colr)?);
    }
    if let Some(logs) = logs {
        entry.extend_from_slice(&wrap(b"logs", logs.as_bytes())?);
    }
    wrap(b"hvc1", &entry)
}

fn log_sample_entry(frames: &AppleLiveStyleFrames<'_>) -> Result<Vec<u8>> {
    // Apple Log's Rec.2020 sample entry includes its own transfer identifier.
    auxiliary_hvc1_sample_entry(
        frames.width,
        frames.height,
        frames.hvcc,
        Some((9, 1, 9)),
        Some("com.apple.rec2020.apple-log"),
    )
}

pub(super) fn metadata_sample_entry(keys: &[(&str, u64)]) -> Result<Vec<u8>> {
    let mut local_keys = Vec::new();
    for (index, &(name, ty)) in keys.iter().enumerate() {
        let mut key_value = b"mdta".to_vec();
        key_value.extend_from_slice(name.as_bytes());
        let mut format = wrap(b"keyd", &key_value)?;
        format.extend_from_slice(&wrap(b"dtyp", &ty.to_be_bytes())?);
        format.extend_from_slice(&wrap(b"sdpd", &wrap(b"sdpi", &[0; 4])?)?);
        local_keys.extend(wrap(&count_usize(index + 1)?.to_be_bytes(), &format)?);
    }
    let mut entry = vec![0; 8];
    entry[7] = 1;
    entry.extend_from_slice(&wrap(b"keys", &local_keys)?);
    wrap(b"mebx", &entry)
}

/// A display-ordered derived track. Auxiliary video tracks have a pixel canvas
/// and `udta/tagc` tag; metadata tracks carry `mebx` timed metadata samples.
pub(super) struct DerivedTrack<'a> {
    pub header: &'a [u8],
    pub id: u32,
    pub main_id: u32,
    pub timescale: u32,
    pub canvas: Option<[u16; 2]>,
    pub tag: Option<&'a str>,
    pub deltas: &'a [u32],
}

impl DerivedTrack<'_> {
    pub fn pack(&self, entry: &[u8], sizes: &[u32], offset: u64) -> Result<Vec<u8>> {
        let auxiliary = self.canvas.is_some();
        let mut tkhd = self.header.to_vec();
        let (id_at, dimensions_at) = match tkhd.first() {
            Some(0) => (12, 76),
            Some(1) => (20, 88),
            _ => return Err(invalid("unsupported track header")),
        };
        if tkhd.len() != dimensions_at + 8 {
            return Err(invalid("invalid track header length"));
        }
        tkhd[1..4].copy_from_slice(&[0, 0, if auxiliary { 14 } else { 15 }]);
        tkhd[id_at..id_at + 4].copy_from_slice(&self.id.to_be_bytes());
        let dimensions = self.canvas.unwrap_or_default();
        let (stored_dimensions, _) = tkhd[dimensions_at..].as_chunks_mut::<4>();
        for (target, dimension) in stored_dimensions.iter_mut().zip(dimensions) {
            *target = (u32::from(dimension) << 16).to_be_bytes();
        }
        let mut data = wrap(b"tkhd", &tkhd)?;
        let media = self.main_id.to_be_bytes();
        if auxiliary {
            let mut aperture = Vec::new();
            for k in [b"clef", b"prof", b"enof"] {
                aperture.extend_from_slice(&table(k, dimensions.map(|d| u32::from(d) << 16))?);
            }
            data.extend_from_slice(&wrap(b"tapt", &aperture)?);
            data.extend_from_slice(&wrap(b"tref", &wrap(b"vmap", &media)?)?);
        } else {
            let mut references = wrap(b"cdsc", &media)?;
            references.extend_from_slice(&wrap(b"cdep", &media)?);
            data.extend_from_slice(&wrap(b"tref", &references)?);
        }
        let duration = self
            .deltas
            .iter()
            .try_fold(0u32, |total, &delta| total.checked_add(delta))
            .ok_or_else(|| invalid("video duration exceeds the media header"))?;
        let mut mdia = table(b"mdhd", [0, 0, self.timescale, duration, 0x55c40000])?;
        let mut minf = if auxiliary {
            mdia.extend_from_slice(&handler(b"mhlr", b"auxv", b"Core Media Auxiliary Picture")?);
            wrap(b"vmhd", &[0, 0, 0, 1, 0, 64, 128, 0, 128, 0, 128, 0])?
        } else {
            mdia.extend_from_slice(&handler(b"mhlr", b"meta", b"Core Media Metadata")?);
            wrap(
                b"gmhd",
                &wrap(
                    b"gmin",
                    &[0, 0, 0, 0, 0, 64, 128, 0, 128, 0, 128, 0, 0, 0, 0, 0],
                )?,
            )?
        };
        minf.extend_from_slice(&handler(b"dhlr", b"alis", b"Core Media Data Handler")?);
        let mut dref = vec![0; 4];
        push32(&mut dref, 1);
        dref.extend_from_slice(&wrap(b"alis", &[0, 0, 0, 1])?);
        minf.extend_from_slice(&wrap(b"dinf", &wrap(b"dref", &dref)?)?);
        minf.extend_from_slice(&sample_tables(entry, self.deltas, sizes, offset)?);
        mdia.extend_from_slice(&wrap(b"minf", &minf)?);
        data.extend_from_slice(&wrap(b"mdia", &mdia)?);
        if auxiliary {
            let tag = self.tag.unwrap_or(THUMBNAIL_NAME);
            data.extend_from_slice(&wrap(b"udta", &wrap(b"tagc", tag.as_bytes())?)?);
        }
        wrap(b"trak", &data)
    }
}

fn append_styles_metadata(
    data: &[u8],
    meta: &BoxHeader,
    controls: AppleLiveStyleControls,
) -> Result<Vec<u8>> {
    let children = parse_boxes(data, meta.payload_range())?;
    let keys_box = box_child(&children, b"keys")?;
    let items_box = box_child(&children, b"ilst")?;
    let original_keys = &data[keys_box.payload_range()];
    let mut keys = original_keys.to_vec();
    let original_count = u32_at(&keys, 4)?;
    let parsed = parse_boxes(data, keys_box.data_start + 8..keys_box.data_end)?;
    if usize::try_from(original_count).ok() != Some(parsed.len()) {
        return Err(invalid("invalid keys count"));
    }
    let mut items = data[items_box.payload_range()].to_vec();
    let tone = controls.tone.to_be_bytes();
    let color = controls.color.to_be_bytes();
    let intensity = controls.intensity.to_be_bytes();
    let version = 1u32.to_be_bytes();
    let bypassed = [u8::from(controls.bypassed)];
    let cast = controls.cast.to_be_bytes();
    let texture_preset = controls.texture_preset.to_be_bytes();
    let texture_intensity = controls.texture_intensity.to_be_bytes();
    let texture_grain = controls.texture_grain.to_be_bytes();
    let fields: [(&str, u32, &[u8]); 10] = [
        ("smartstyle.rendering-version", 21, &version),
        ("smartstyle.tone", 23, &tone),
        ("smartstyle.color", 23, &color),
        ("smartstyle.intensity", 23, &intensity),
        ("smartstyle.bypassed", 21, &bypassed),
        ("smartstyle.cast", 21, &cast),
        ("texturestyle.rendering-version", 21, &version),
        ("texturestyle.preset", 21, &texture_preset),
        ("texturestyle.intensity", 23, &texture_intensity),
        ("texturestyle.grain", 23, &texture_grain),
    ];
    let mut index = original_count;
    for (key, format, value) in fields {
        let name = format!("com.apple.quicktime.{key}");
        if parsed
            .iter()
            .any(|header| data[header.payload_range()] == *name.as_bytes())
        {
            return Err(invalid("input already has style rendering metadata"));
        }
        keys.extend_from_slice(&wrap(b"mdta", name.as_bytes())?);
        index = index
            .checked_add(1)
            .ok_or_else(|| FormatError::overflow(CONTEXT))?;
        let mut item = format.to_be_bytes().to_vec();
        item.extend_from_slice(&[0; 4]);
        item.extend_from_slice(value);
        items.extend_from_slice(&make_box(
            FourCC::new(index.to_be_bytes()),
            &wrap(b"data", &item)?,
        )?);
    }
    keys[4..8].copy_from_slice(&index.to_be_bytes());
    let mut rebuilt = Vec::new();
    for item in children {
        match item.kind.as_bytes() {
            b"keys" => rebuilt.extend_from_slice(&wrap(b"keys", &keys)?),
            b"ilst" => rebuilt.extend_from_slice(&wrap(b"ilst", &items)?),
            _ => rebuilt.extend_from_slice(&data[item.box_range()]),
        }
    }
    wrap(b"meta", &rebuilt)
}

// The Photos saver needs a version-1 QuickTime sound description to pass AAC
// through with its magic cookie. Only the sample description changes.
fn quicktime_aac_track(
    data: &[u8],
    track: &BoxHeader,
    format: &AppleLiveStyleAac,
) -> Result<Option<Vec<u8>>> {
    let children = parse_boxes(data, track.payload_range())?;
    let mdia = box_child(&children, b"mdia")?;
    let media = parse_boxes(data, mdia.payload_range())?;
    let handler = &data[box_child(&media, b"hdlr")?.payload_range()];
    if handler.get(8..12) != Some(b"soun") {
        return Ok(None);
    }
    let minf = box_child(&media, b"minf")?;
    let minf_children = parse_boxes(data, minf.payload_range())?;
    let stbl = box_child(&minf_children, b"stbl")?;
    let tables = parse_boxes(data, stbl.payload_range())?;
    let stsd = box_child(&tables, b"stsd")?;
    let descriptions = &data[stsd.payload_range()];
    if descriptions.len() < 8 {
        return Err(invalid("truncated audio sample description"));
    }
    let entries = parse_boxes(data, stsd.data_start + 8..stsd.data_end)?;
    let mut replacement = descriptions[..8].to_vec();
    let mut changed = false;
    for entry in entries {
        let body = &data[entry.payload_range()];
        if entry.kind != four(b"mp4a")
            || body.get(8..10) != Some(&[0, 0])
            || body.get(18..20) != Some(&[0, 16])
        {
            replacement.extend_from_slice(&data[entry.box_range()]);
            continue;
        }
        let extensions = parse_boxes(data, entry.data_start + 28..entry.data_end)?;
        let esds = extensions
            .iter()
            .find(|extension| extension.kind == four(b"esds"));
        let has_wave = extensions
            .iter()
            .any(|extension| extension.kind == four(b"wave"));
        match (has_wave, esds) {
            (false, Some(esds)) => {
                let mut wave = wrap(b"frma", b"mp4a")?;
                wave.extend_from_slice(&wrap(b"mp4a", &[0; 4])?);
                wave.extend_from_slice(&data[esds.box_range()]);
                wave.extend_from_slice(&wrap(b"\0\0\0\0", &[])?);
                let mut version_one = body[..28].to_vec();
                let channels = u16::try_from(format.channel_count)
                    .map_err(|_| invalid("AAC channel count exceeds the sample description"))?;
                version_one[8..10].copy_from_slice(&1u16.to_be_bytes());
                version_one[16..18].copy_from_slice(&channels.to_be_bytes());
                version_one[20..22].copy_from_slice(&(-2i16).to_be_bytes());
                let bytes_per_sample = 2;
                let bytes_per_frame = format
                    .channel_count
                    .checked_mul(bytes_per_sample)
                    .ok_or_else(|| FormatError::overflow(CONTEXT))?;
                for word in [
                    format.frames_per_packet,
                    0,
                    bytes_per_frame,
                    bytes_per_sample,
                ] {
                    push32(&mut version_one, word);
                }
                version_one.extend_from_slice(&data[entry.data_start + 28..esds.box_start]);
                version_one.extend_from_slice(&wrap(b"wave", &wave)?);
                version_one.extend_from_slice(&data[esds.data_end..entry.data_end]);
                replacement.extend_from_slice(&wrap(b"mp4a", &version_one)?);
                changed = true;
            }
            _ => replacement.extend_from_slice(&data[entry.box_range()]),
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut rebuilt = wrap(b"stsd", &replacement)?;
    for (parent, child) in [(stbl, stsd), (minf, stbl), (mdia, minf), (track, mdia)] {
        rebuilt = replace_one_child(data, parent, child, &rebuilt)?;
    }
    Ok(Some(rebuilt))
}

fn replace_one_child(
    data: &[u8],
    parent: &BoxHeader,
    child: &BoxHeader,
    bytes: &[u8],
) -> Result<Vec<u8>> {
    let payload = [
        &data[parent.data_start..child.box_start],
        bytes,
        &data[child.data_end..parent.data_end],
    ]
    .concat();
    make_box(parent.kind, &payload)
}

pub(super) fn boundary_deltas(boundaries: &[u64]) -> Result<Vec<u32>> {
    boundaries
        .windows(2)
        .map(|range| {
            range[1]
                .checked_sub(range[0])
                .filter(|value| *value > 0)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| invalid("invalid presentation sample duration"))
        })
        .collect()
}

/// Preserve the canonical movie's original media bytes and track offsets.
/// These new tracks describe an unstyled motion complement. Each displayed
/// frame has its own valid reference even when it cannot use matte interpolation.
pub fn add_apple_live_style_tracks(
    movie: &[u8],
    frames: &AppleLiveStyleFrames<'_>,
) -> Result<Vec<u8>> {
    add_apple_live_style_tracks_with_options(
        movie,
        &AppleLiveStyleMovieOptions {
            frames: AppleLiveStyleFrames {
                track_id: frames.track_id,
                timescale: frames.timescale,
                boundaries: frames.boundaries,
                width: frames.width,
                height: frames.height,
                hvcc: frames.hvcc,
                thumbnail_samples: frames.thumbnail_samples,
                style_properties: frames.style_properties,
                texture_properties: frames.texture_properties,
                aac: frames.aac,
            },
            per_frame_texture_properties: &[],
            extra_auxiliary_tracks: &[],
            controls: AppleLiveStyleControls::default(),
        },
    )
}

/// Preserve the canonical movie's original media bytes and track offsets while
/// adding Linear Thumbnail, SmartStyle/TextureStyle timed metadata, optional
/// auxiliary video tracks (such as Person/Skin/Sky mattes or StyleDeltaMap),
/// and configurable static style controls.
pub fn add_apple_live_style_tracks_with_options(
    movie: &[u8],
    options: &AppleLiveStyleMovieOptions<'_>,
) -> Result<Vec<u8>> {
    let frames = &options.frames;
    let count = frames.thumbnail_samples.len();
    if count == 0
        || frames.timescale == 0
        || frames.boundaries.len() != count + 1
        || frames.boundaries.first() != Some(&0)
        || frames.style_properties.len() != count
        || frames.width == 0
        || frames.height == 0
        || frames.hvcc.is_empty()
    {
        return Err(invalid(
            "inconsistent style samples or unsupported nonzero start",
        ));
    }
    if !options.per_frame_texture_properties.is_empty()
        && options.per_frame_texture_properties.len() != count
    {
        return Err(invalid(
            "per-frame texture metadata count must match display frames",
        ));
    }
    let deltas = boundary_deltas(frames.boundaries)?;
    let top = parse_boxes(movie, 0..movie.len())?;
    let moov = box_child(&top, b"moov")?;
    let moov_at_end = moov.data_end == movie.len();
    let children = parse_boxes(movie, moov.payload_range())?;
    let meta = box_child(&children, b"meta")?;
    let header = box_child(&children, b"mvhd")?;
    let mut mvhd = movie[header.payload_range()].to_vec();
    let next_id_at = mvhd
        .len()
        .checked_sub(4)
        .ok_or_else(|| invalid("truncated movie header"))?;
    let mut max_id = 0;
    let mut main = None;
    let mut quicktime_audio = Vec::new();
    for track in children
        .iter()
        .filter(|header| header.kind == four(b"trak"))
    {
        let children = parse_boxes(movie, track.payload_range())?;
        let tkhd = &movie[box_child(&children, b"tkhd")?.payload_range()];
        let id = track_id(tkhd)?;
        max_id = max_id.max(id);
        if let Some(format) = frames.aac.iter().find(|format| format.track_id == id) {
            if let Some(rebuilt) = quicktime_aac_track(movie, track, format)? {
                quicktime_audio.push((track.box_start, rebuilt));
            }
        }
        if id == frames.track_id {
            let mdia = box_child(&children, b"mdia")?;
            let media = parse_boxes(movie, mdia.payload_range())?;
            let handler = &movie[box_child(&media, b"hdlr")?.payload_range()];
            if handler.get(8..12) != Some(b"vide") {
                return Err(invalid("decoded track is not a primary video track"));
            }
            main = Some(tkhd);
        }
    }
    let main = main.ok_or_else(|| invalid("decoded source track is not in the movie"))?;
    let mut id = max_id
        .checked_add(1)
        .ok_or_else(|| FormatError::overflow(CONTEXT))?;
    let overlay_start = if moov_at_end {
        u64::try_from(moov.box_start).map_err(|_| FormatError::overflow(CONTEXT))?
    } else {
        u64::try_from(movie.len()).map_err(|_| FormatError::overflow(CONTEXT))?
    };
    let mut payload = Vec::new();
    let mut added = Vec::new();
    #[derive(Clone, Copy)]
    enum Resource {
        Thumbnail,
        SemanticStyle,
        TextureStyle,
    }
    for (kind, entry) in [
        (Resource::Thumbnail, log_sample_entry(frames)?),
        (
            Resource::SemanticStyle,
            metadata_sample_entry(&[(STYLE_NAME, 0)])?,
        ),
        (
            Resource::TextureStyle,
            metadata_sample_entry(&[(TEXTURE_NAME, 0)])?,
        ),
    ] {
        let offset = overlay_start + 8 + payload.len() as u64;
        let mut sizes = Vec::with_capacity(count);
        for index in 0..count {
            let sample = match kind {
                Resource::Thumbnail => &frames.thumbnail_samples[index],
                Resource::SemanticStyle => &frames.style_properties[index],
                Resource::TextureStyle => {
                    if !options.per_frame_texture_properties.is_empty() {
                        &options.per_frame_texture_properties[index]
                    } else {
                        frames.texture_properties
                    }
                }
            };
            if sample.is_empty() {
                return Err(invalid("empty style sample"));
            }
            let mut size = count_usize(sample.len())?;
            if !matches!(kind, Resource::Thumbnail) {
                if !sample.starts_with(b"bplist00") {
                    return Err(invalid("style property list is not binary"));
                }
                size = size
                    .checked_add(8)
                    .ok_or_else(|| FormatError::overflow(CONTEXT))?;
                push32(&mut payload, size);
                push32(&mut payload, 1);
            }
            payload.extend_from_slice(sample);
            sizes.push(size);
        }
        added.extend_from_slice(
            &DerivedTrack {
                header: main,
                id,
                main_id: frames.track_id,
                timescale: frames.timescale,
                canvas: matches!(kind, Resource::Thumbnail)
                    .then_some([frames.width, frames.height]),
                tag: matches!(kind, Resource::Thumbnail).then_some(THUMBNAIL_NAME),
                deltas: &deltas,
            }
            .pack(&entry, &sizes, offset)?,
        );
        id = id
            .checked_add(1)
            .ok_or_else(|| FormatError::overflow(CONTEXT))?;
    }
    for aux in options.extra_auxiliary_tracks {
        if aux.tag.is_empty()
            || aux.width == 0
            || aux.height == 0
            || aux.sample_entry.is_empty()
            || aux.samples.is_empty()
            || aux.boundaries.len() != aux.samples.len() + 1
            || aux.boundaries.first() != Some(&0)
        {
            return Err(invalid("invalid auxiliary video track specification"));
        }
        let aux_deltas = boundary_deltas(aux.boundaries)?;
        let offset = overlay_start + 8 + payload.len() as u64;
        let mut sizes = Vec::with_capacity(aux.samples.len());
        for sample in aux.samples {
            if sample.is_empty() {
                return Err(invalid("empty auxiliary video sample"));
            }
            let size = count_usize(sample.len())?;
            payload.extend_from_slice(sample);
            sizes.push(size);
        }
        added.extend_from_slice(
            &DerivedTrack {
                header: main,
                id,
                main_id: frames.track_id,
                timescale: frames.timescale,
                canvas: Some([aux.width, aux.height]),
                tag: Some(aux.tag),
                deltas: &aux_deltas,
            }
            .pack(aux.sample_entry, &sizes, offset)?,
        );
        id = id
            .checked_add(1)
            .ok_or_else(|| FormatError::overflow(CONTEXT))?;
    }
    mvhd[next_id_at..].copy_from_slice(&id.to_be_bytes());
    let mut new_header = Vec::new();
    for atom in &children {
        if atom.kind == four(b"meta") {
            new_header.extend_from_slice(&append_styles_metadata(movie, meta, options.controls)?);
        } else if atom.kind == four(b"mvhd") {
            new_header.extend_from_slice(&wrap(b"mvhd", &mvhd)?);
        } else if let Some((_, rebuilt)) = quicktime_audio
            .iter()
            .find(|(start, _)| *start == atom.box_start)
        {
            new_header.extend_from_slice(rebuilt);
        } else {
            new_header.extend_from_slice(&movie[atom.box_range()]);
        }
    }
    // Keep the original track order. Some consumers select the first video
    // track without interpreting the auxiliary handler.
    new_header.extend_from_slice(&added);
    let overlay = wrap(b"mdat", &payload)?;
    if overlay.len() != payload.len() + 8 {
        return Err(invalid("unexpected extended overlay header"));
    }
    let new_moov = wrap(b"moov", &new_header)?;
    if moov_at_end {
        Ok([&movie[..moov.box_start], overlay.as_slice(), &new_moov].concat())
    } else {
        let mut result = movie.to_vec();
        result[moov.box_start + 4..moov.box_start + 8].copy_from_slice(b"free");
        result.extend_from_slice(&overlay);
        result.extend_from_slice(&new_moov);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(data: &[u8], parent: &BoxHeader, kind: &[u8; 4]) -> BoxHeader {
        box_child(&parse_boxes(data, parent.payload_range()).unwrap(), kind)
            .unwrap()
            .clone()
    }

    #[test]
    fn quicktime_aac_preserves_decoder_config_and_sample_tables() {
        let esds = wrap(b"esds", b"decoder configuration").unwrap();
        let mut sound = vec![0; 28];
        sound[7] = 1;
        sound[16..20].copy_from_slice(&[0, 1, 0, 16]);
        sound.extend_from_slice(&esds);
        let entry = wrap(b"mp4a", &sound).unwrap();
        let tables = sample_tables(&entry, &[1024, 1024, 960], &[60, 50, 70], 4096).unwrap();
        let minf = wrap(b"minf", &tables).unwrap();
        let mut media = handler(b"mhlr", b"soun", b"SoundHandler").unwrap();
        media.extend(minf);
        let original = wrap(b"trak", &wrap(b"mdia", &media).unwrap()).unwrap();
        let track = |data: &[u8]| parse_boxes(data, 0..data.len()).unwrap().remove(0);
        let format = AppleLiveStyleAac {
            track_id: 1,
            frames_per_packet: 1024,
            channel_count: 1,
        };
        let rebuilt = quicktime_aac_track(&original, &track(&original), &format)
            .unwrap()
            .unwrap();
        let table_box = |data: &[u8]| {
            let media = child(data, &track(data), b"mdia");
            let minf = child(data, &media, b"minf");
            child(data, &minf, b"stbl")
        };
        let before = table_box(&original);
        let after = table_box(&rebuilt);
        for kind in [b"stts", b"stsc", b"stsz", b"stco"] {
            assert_eq!(
                original[child(&original, &before, kind).box_range()],
                rebuilt[child(&rebuilt, &after, kind).box_range()]
            );
        }
        let stsd = child(&rebuilt, &after, b"stsd");
        let [entry] = &parse_boxes(&rebuilt, stsd.data_start + 8..stsd.data_end).unwrap()[..]
        else {
            panic!("expected one audio sample description");
        };
        let body = &rebuilt[entry.payload_range()];
        assert_eq!(&body[8..10], &1_u16.to_be_bytes());
        assert_eq!(&body[20..22], &(-2_i16).to_be_bytes());
        let packet_fields = [1024_u32, 0, 2, 2].map(u32::to_be_bytes).concat();
        assert_eq!(&body[28..44], packet_fields);
        let [wave] = &parse_boxes(&rebuilt, entry.data_start + 44..entry.data_end).unwrap()[..]
        else {
            panic!("expected one wave box");
        };
        assert_eq!(wave.kind, four(b"wave"));
        let config = child(&rebuilt, wave, b"esds");
        assert_eq!(rebuilt[config.box_range()], esds);
        assert!(quicktime_aac_track(&rebuilt, &track(&rebuilt), &format)
            .unwrap()
            .is_none());
    }
}
