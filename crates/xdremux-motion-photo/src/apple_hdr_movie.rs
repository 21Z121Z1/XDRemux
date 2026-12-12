//! Replace the primary HEVC presentation while retaining the Apple companion tracks.
use xdremux_format::isobmff::{make_box, parse_boxes, BoxHeader};
use xdremux_format::{parse_hvcc_profile, FormatError, FourCC, Result};

#[path = "cinematic.rs"]
mod cinematic;
pub use cinematic::add_cinematic_center_focus;

fn invalid(message: impl Into<String>) -> FormatError {
    FormatError::invalid("Live Photo HDR MOV", message)
}
fn four(kind: &[u8; 4]) -> FourCC {
    FourCC::new(*kind)
}
fn atom(kind: &[u8; 4], data: &[u8]) -> Result<Vec<u8>> {
    make_box(four(kind), data)
}
fn bytes<const L: usize>(data: &[u8], at: usize) -> Result<[u8; L]> {
    data.get(at..at.saturating_add(L))
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| invalid("truncated movie field"))
}
fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(bytes(data, at)?))
}
fn optional<'a>(atoms: &'a [BoxHeader], kind: &[u8; 4]) -> Result<Option<&'a BoxHeader>> {
    let mut matches = atoms.iter().filter(|v| v.kind == four(kind));
    let found = matches.next();
    if matches.next().is_some() {
        return Err(invalid(format!("duplicate {} atom", four(kind))));
    }
    Ok(found)
}
fn required<'a>(atoms: &'a [BoxHeader], kind: &[u8; 4]) -> Result<&'a BoxHeader> {
    optional(atoms, kind)?.ok_or_else(|| invalid(format!("missing {} atom", four(kind))))
}
fn clock(data: &[u8]) -> Result<(u32, u64)> {
    match data.first() {
        Some(0) => Ok((u32_at(data, 12)?, u64::from(u32_at(data, 16)?))),
        Some(1) => Ok((u32_at(data, 20)?, u64::from_be_bytes(bytes(data, 24)?))),
        _ => Err(invalid("unsupported movie timescale header")),
    }
}
fn words(data: &[u8], offset: usize, count: u32, stride: usize) -> Result<&[u8]> {
    let payload = data
        .get(offset..)
        .ok_or_else(|| invalid("truncated sample table"))?;
    if payload.len() != (count as usize).saturating_mul(stride) {
        return Err(invalid(
            "sample table entry count differs from its byte length",
        ));
    }
    Ok(payload)
}

struct Movie<'a> {
    data: &'a [u8],
    top: Vec<BoxHeader>,
    moov: BoxHeader,
    header: Vec<BoxHeader>,
    track: BoxHeader,
    track_children: Vec<BoxHeader>,
    media: Vec<BoxHeader>,
    info: Vec<BoxHeader>,
    tables: Vec<BoxHeader>,
    entry_start: usize,
    entry: BoxHeader,
    movie_scale: u32,
    media_scale: u32,
    media_duration: u64,
    track_id: u32,
}

impl<'a> Movie<'a> {
    fn read(data: &'a [u8], track_id: Option<u32>) -> Result<Self> {
        Self::read_video_codec(data, track_id, Some(b"hvc1"))
    }

    fn read_video(data: &'a [u8], track_id: Option<u32>, codec: &[u8; 4]) -> Result<Self> {
        Self::read_video_codec(data, track_id, Some(codec))
    }

    fn read_any_video(data: &'a [u8], track_id: Option<u32>) -> Result<Self> {
        Self::read_video_codec(data, track_id, None)
    }

    fn read_video_codec(
        data: &'a [u8],
        track_id: Option<u32>,
        codec: Option<&[u8; 4]>,
    ) -> Result<Self> {
        let top = parse_boxes(data, 0..data.len())?;
        if top.iter().any(|b| {
            !matches!(
                b.kind.as_bytes(),
                b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip"
            )
        }) {
            return Err(invalid("unsupported fragmented or externally indexed MOV"));
        }
        let moov = required(&top, b"moov")?.clone();
        let header = parse_boxes(data, moov.payload_range())?;
        let (movie_scale, _) = clock(&data[required(&header, b"mvhd")?.payload_range()])?;
        let mut primary = None;
        for trak in header.iter().filter(|atom| atom.kind == four(b"trak")) {
            let children = parse_boxes(data, trak.payload_range())?;
            let tkhd = &data[required(&children, b"tkhd")?.payload_range()];
            let id = match tkhd.first() {
                Some(0) => u32_at(tkhd, 12)?,
                Some(1) => u32_at(tkhd, 20)?,
                _ => return Err(invalid("unsupported tkhd version")),
            };
            let media = parse_boxes(data, required(&children, b"mdia")?.payload_range())?;
            if &bytes::<4>(&data[required(&media, b"hdlr")?.payload_range()], 8)? != b"vide"
                || track_id.is_some_and(|expected| expected != id)
            {
                continue;
            }
            if primary
                .replace((trak.clone(), children, media, id))
                .is_some()
            {
                return Err(invalid("ambiguous primary video track"));
            }
        }
        let (track, track_children, media, track_id) =
            primary.ok_or_else(|| invalid("missing primary video track"))?;
        let (media_scale, media_duration) =
            clock(&data[required(&media, b"mdhd")?.payload_range()])?;
        if movie_scale == 0 || media_scale == 0 {
            return Err(invalid("zero movie or media timescale"));
        }
        let info = parse_boxes(data, required(&media, b"minf")?.payload_range())?;
        let tables = parse_boxes(data, required(&info, b"stbl")?.payload_range())?;
        let stsd = required(&tables, b"stsd")?;
        let entry_start = stsd.data_start + 8;
        if u32_at(data, stsd.data_start + 4)? != 1 || entry_start >= stsd.data_end {
            return Err(invalid("expected one primary sample description"));
        }
        let entries = parse_boxes(data, entry_start..stsd.data_end)?;
        let entry = match codec {
            Some(expected) => required(&entries, expected)?.clone(),
            None => {
                if let Some(found) = optional(&entries, b"hvc1")? {
                    found.clone()
                } else if let Some(found) = optional(&entries, b"hev1")? {
                    found.clone()
                } else if let Some(found) = optional(&entries, b"avc1")? {
                    found.clone()
                } else {
                    return Err(invalid("unsupported primary video codec sample entry"));
                }
            }
        };
        if entries.len() != 1 || entry.payload_range().len() < 78 {
            return Err(invalid("unsupported primary video sample entry"));
        }
        Ok(Self {
            data,
            top,
            moov,
            header,
            track,
            track_children,
            media,
            info,
            tables,
            entry_start,
            entry,
            movie_scale,
            media_scale,
            media_duration,
            track_id,
        })
    }

    fn dimensions(&self) -> Result<(u16, u16)> {
        let payload = &self.data[self.entry.payload_range()];
        let dimensions = (
            u16::from_be_bytes(bytes(payload, 24)?),
            u16::from_be_bytes(bytes(payload, 26)?),
        );
        if dimensions.0 == 0 || dimensions.1 == 0 {
            return Err(invalid("empty coded canvas"));
        }
        Ok(dimensions)
    }

    fn sample_entry_children(&self) -> Result<Vec<BoxHeader>> {
        let start = self.entry.data_start + 78;
        let end = self.entry.data_end;
        match parse_boxes(self.data, start..end) {
            // Apple QuickTime visual sample entries use a four-byte terminator.
            Err(_) if end - start >= 4 && self.data[end - 4..end] == [0; 4] => {
                parse_boxes(self.data, start..end - 4)
            }
            parsed => parsed,
        }
    }

    fn sizes(&self) -> Result<(usize, u64)> {
        let sizes = &self.data[required(&self.tables, b"stsz")?.payload_range()];
        let fixed_size = u32_at(sizes, 4)?;
        let count = u32_at(sizes, 8)?;
        if count == 0 || count as usize > self.data.len() {
            return Err(invalid("invalid primary sample count"));
        }
        let total = if fixed_size != 0 {
            words(sizes, 12, 0, 4)?;
            u64::from(fixed_size) * u64::from(count)
        } else {
            words(sizes, 12, count, 4)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u64::from(u32::from_be_bytes(*b)))
                .sum()
        };
        if total == 0 || total > self.data.len() as u64 {
            return Err(invalid("invalid primary sample size"));
        }
        Ok((count as usize, total))
    }

    // Live Photo primary edits are at normal speed. Preserve their exact
    // presentation start and end even when decoding order differs.
    fn edit(&self) -> Result<(i64, u64)> {
        let Some(edts) = optional(&self.track_children, b"edts")? else {
            let duration = self
                .media_duration
                .checked_mul(u64::from(self.movie_scale))
                .ok_or_else(|| invalid("movie duration overflow"))?;
            if duration % u64::from(self.media_scale) != 0 {
                return Err(invalid(
                    "primary media duration is not integral in movie ticks",
                ));
            }
            return Ok((0, duration / u64::from(self.media_scale)));
        };
        let children = parse_boxes(self.data, edts.payload_range())?;
        let elst = &self.data[required(&children, b"elst")?.payload_range()];
        if u32_at(elst, 4)? != 1 {
            return Err(invalid("expected one contiguous primary video edit"));
        }
        let (duration, start, rate_at) = match elst.first() {
            Some(0) => (
                u64::from(u32_at(elst, 8)?),
                i64::from(i32::from_be_bytes(bytes(elst, 12)?)),
                16,
            ),
            Some(1) => (
                u64::from_be_bytes(bytes(elst, 8)?),
                i64::from_be_bytes(bytes(elst, 16)?),
                24,
            ),
            _ => return Err(invalid("unsupported primary edit version")),
        };
        if start < 0 || duration == 0 || u32_at(elst, rate_at)? != 0x0001_0000 {
            return Err(invalid("unsupported primary video edit"));
        }
        Ok((start, duration))
    }

    fn presentation(&self) -> Result<Vec<i64>> {
        let (edit_start, _) = self.edit()?;
        Ok(self.presentation_from(edit_start)?.0)
    }

    // Derived tracks that span every sample cannot infer a final duration
    // from a header that disagrees with the decode timeline.
    fn full_presentation(&self, edit_start: i64) -> Result<Vec<i64>> {
        let (times, duration) = self.presentation_from(edit_start)?;
        if duration != self.media_duration {
            return Err(invalid("decode duration differs from the media header"));
        }
        Ok(times)
    }

    fn presentation_from(&self, edit_start: i64) -> Result<(Vec<i64>, u64)> {
        let (count, _) = self.sizes()?;
        let steps = &self.data[required(&self.tables, b"stts")?.payload_range()];
        let mut elapsed = 0i64;
        let mut times = Vec::with_capacity(count);
        for pair in words(steps, 8, u32_at(steps, 4)?, 8)?.as_chunks::<8>().0 {
            let n = u32_at(pair, 0)? as usize;
            let delta = i64::from(u32_at(pair, 4)?);
            if n > count - times.len() || delta == 0 {
                return Err(invalid("invalid primary decode timing"));
            }
            for _ in 0..n {
                times.push(elapsed - edit_start);
                elapsed = elapsed
                    .checked_add(delta)
                    .ok_or_else(|| invalid("decode time overflow"))?;
            }
        }
        if times.len() != count {
            return Err(invalid("primary decode timing has missing samples"));
        }
        if let Some(ctts) = optional(&self.tables, b"ctts")? {
            let data = &self.data[ctts.payload_range()];
            // QuickTime camera tracks can carry signed version-0 offsets.
            // The composition shift box declares the negative range in use.
            let composition_shift =
                optional(&self.tables, b"cslg")?.map(|atom| &self.data[atom.payload_range()]);
            let signed_v0 = match composition_shift {
                Some(data) if data.first() == Some(&0) => i32::from_be_bytes(bytes(data, 8)?) < 0,
                Some(data) if data.first() == Some(&1) => i64::from_be_bytes(bytes(data, 12)?) < 0,
                Some(_) => return Err(invalid("unsupported composition shift version")),
                None => false,
            };
            let mut at = 0usize;
            for pair in words(data, 8, u32_at(data, 4)?, 8)?.as_chunks::<8>().0 {
                let end = at
                    .checked_add(u32_at(pair, 0)? as usize)
                    .ok_or_else(|| invalid("composition time overflow"))?;
                let offset = match data[0] {
                    0 if !signed_v0 => i64::from(u32_at(pair, 4)?),
                    0 | 1 => i64::from(i32::from_be_bytes(bytes(pair, 4)?)),
                    _ => return Err(invalid("unsupported composition time version")),
                };
                for pts in times
                    .get_mut(at..end)
                    .ok_or_else(|| invalid("too many composition offsets"))?
                {
                    *pts = pts
                        .checked_add(offset)
                        .ok_or_else(|| invalid("composition time overflow"))?;
                }
                at = end;
            }
            if at != count {
                return Err(invalid("missing composition offsets"));
            }
        }
        times.sort_unstable();
        if times[0] < 0 || times.windows(2).any(|v| v[0] >= v[1]) {
            return Err(invalid("invalid primary presentation timeline"));
        }
        Ok((times, elapsed as u64))
    }
}

/// Coded HLG frame boundaries in the media clock, with one exclusive endpoint.
/// A derived track need not round this endpoint through the movie timescale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveHlgTimeline {
    pub track_id: u32,
    pub timescale: u32,
    pub boundaries: Vec<u64>,
}

pub fn live_hlg_timeline(data: &[u8]) -> Result<LiveHlgTimeline> {
    use xdremux_format::{hvcc_vui_color, ChromaSampling, HevcVuiColor};
    let movie = Movie::read(data, None)?;
    let ext = movie.sample_entry_children()?;
    let hvcc = &data[required(&ext, b"hvcC")?.payload_range()];
    let config = parse_hvcc_profile(hvcc)?;
    let expected = HevcVuiColor {
        full_range: false,
        primaries: 9,
        transfer: 18,
        matrix: 9,
    };
    let color = &data[required(&ext, b"colr")?.payload_range()];
    if config.general_profile_idc != 2
        || config.chroma_sampling != ChromaSampling::Yuv420
        || config.luma_bit_depth != 10
        || config.chroma_bit_depth != 10
        || hvcc_vui_color(hvcc)? != Some(expected)
        || !(color == b"nclx\x00\x09\x00\x12\x00\x09\x00"
            || color == b"nclc\x00\x09\x00\x12\x00\x09")
    {
        return Err(invalid(
            "expected matching Main10 limited-range BT.2020 HLG descriptions",
        ));
    }
    let start = if optional(&movie.track_children, b"edts")?.is_some() {
        let (start, duration) = movie.edit()?;
        if u128::from(duration) * u128::from(movie.media_scale)
            != u128::from(movie.media_duration) * u128::from(movie.movie_scale)
        {
            return Err(invalid("trimmed HLG primary is unsupported"));
        }
        start
    } else {
        0
    };
    let (count, _) = movie.sizes()?;
    if count > 4096 {
        return Err(invalid("too many HLG companion frames"));
    }
    let mut boundaries: Vec<u64> = movie
        .full_presentation(start)?
        .into_iter()
        .map(|p| p as u64)
        .collect();
    if boundaries.first() != Some(&0)
        || boundaries.last().is_none_or(|t| *t >= movie.media_duration)
    {
        return Err(invalid("HLG primary does not span its media timeline"));
    }
    boundaries.push(movie.media_duration);
    Ok(LiveHlgTimeline {
        track_id: movie.track_id,
        timescale: movie.media_scale,
        boundaries,
    })
}

/// Primary video timeline, color space hint, and AAC track list for any
/// canonical Live Photo MOV (SDR or HLG, HEVC or H.264).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePrimaryVideoTimeline {
    pub track_id: u32,
    pub width: u16,
    pub height: u16,
    pub timescale: u32,
    pub boundaries: Vec<u64>,
    pub is_hlg: bool,
    pub aac: Vec<crate::apple_style_movie::AppleLiveStyleAac>,
}

pub fn live_primary_video_timeline(data: &[u8]) -> Result<LivePrimaryVideoTimeline> {
    let movie = Movie::read_any_video(data, None)?;
    let (width, height) = movie.dimensions()?;
    let ext = movie.sample_entry_children()?;
    let is_hlg = optional(&ext, b"colr")?.is_some_and(|colr| {
        let bytes = &data[colr.payload_range()];
        matches!(bytes.get(..4), Some(b"nclc" | b"nclx"))
            && bytes.get(4..10) == Some(&[0, 9, 0, 18, 0, 9])
    });
    let start = if optional(&movie.track_children, b"edts")?.is_some() {
        movie.edit()?.0
    } else {
        0
    };
    let (count, _) = movie.sizes()?;
    if count > 4096 {
        return Err(invalid("too many Live Photo companion frames"));
    }
    let mut boundaries: Vec<u64> = movie
        .full_presentation(start)?
        .into_iter()
        .map(|p| p as u64)
        .collect();
    if boundaries.is_empty() {
        return Err(invalid("Live Photo primary track has no frames"));
    }
    let end = movie
        .media_duration
        .max(boundaries.last().copied().unwrap_or(0).saturating_add(1));
    boundaries.push(end);

    let mut aac = Vec::new();
    for trak in movie
        .header
        .iter()
        .filter(|atom| atom.kind == four(b"trak"))
    {
        let Ok(children) = parse_boxes(data, trak.payload_range()) else {
            continue;
        };
        let Ok(tkhd_box) = required(&children, b"tkhd") else {
            continue;
        };
        let tkhd = &data[tkhd_box.payload_range()];
        let id = match tkhd.first() {
            Some(0) => u32_at(tkhd, 12).ok(),
            Some(1) => u32_at(tkhd, 20).ok(),
            _ => None,
        };
        let Some(track_id) = id else { continue };
        let Ok(mdia_box) = required(&children, b"mdia") else {
            continue;
        };
        let Ok(media) = parse_boxes(data, mdia_box.payload_range()) else {
            continue;
        };
        let Ok(hdlr) = required(&media, b"hdlr") else {
            continue;
        };
        if data[hdlr.payload_range()].get(8..12) != Some(b"soun") {
            continue;
        }
        let Ok(minf_box) = required(&media, b"minf") else {
            continue;
        };
        let Ok(minf) = parse_boxes(data, minf_box.payload_range()) else {
            continue;
        };
        let Ok(stbl_box) = required(&minf, b"stbl") else {
            continue;
        };
        let Ok(stbl) = parse_boxes(data, stbl_box.payload_range()) else {
            continue;
        };
        let Ok(stsd) = required(&stbl, b"stsd") else {
            continue;
        };
        if stsd.data_start + 8 >= stsd.data_end {
            continue;
        }
        let Ok(entries) = parse_boxes(data, stsd.data_start + 8..stsd.data_end) else {
            continue;
        };
        for entry in entries {
            if entry.kind == four(b"mp4a") {
                let body = &data[entry.payload_range()];
                if body.len() >= 28 {
                    let channels = u32::from(u16::from_be_bytes([body[16], body[17]])).max(1);
                    aac.push(crate::apple_style_movie::AppleLiveStyleAac {
                        track_id,
                        frames_per_packet: 1024,
                        channel_count: channels,
                    });
                }
            }
        }
    }

    Ok(LivePrimaryVideoTimeline {
        track_id: movie.track_id,
        width,
        height,
        timescale: movie.media_scale,
        boundaries,
        is_hlg,
        aac,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveHdrPrimary {
    pub track_id: u32,
    pub width: u16,
    pub height: u16,
    pub media_timescale: u32,
    pub movie_timescale: u32,
    pub presentation_ticks: Vec<i64>,
    pub movie_duration: u64,
    pub bits_per_second: u64,
}

pub fn live_hdr_primary(data: &[u8]) -> Result<LiveHdrPrimary> {
    let movie = Movie::read(data, None)?;
    let (width, height) = movie.dimensions()?;
    let (_, duration) = movie.edit()?;
    let (_, size) = movie.sizes()?;
    // The stream rate uses its media sample duration, which may include
    // encoder dwell outside the movie's presentation edit.
    if movie.media_duration == 0 {
        return Err(invalid("zero primary media duration"));
    }
    let duration_ticks = u128::from(movie.media_duration);
    let bits_per_second = u64::try_from(
        (u128::from(size) * 8 * u128::from(movie.media_scale) + duration_ticks / 2)
            / duration_ticks,
    )
    .map_err(|_| invalid("primary video bitrate overflows"))?;
    Ok(LiveHdrPrimary {
        track_id: movie.track_id,
        width,
        height,
        media_timescale: movie.media_scale,
        movie_timescale: movie.movie_scale,
        presentation_ticks: movie.presentation()?,
        movie_duration: duration,
        bits_per_second,
    })
}

fn rebuild(
    data: &[u8],
    parent: &BoxHeader,
    children: &[BoxHeader],
    substitute: impl Fn(&BoxHeader) -> Result<Option<Vec<u8>>>,
) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    for child in children {
        if let Some(value) = substitute(child)? {
            payload.extend(value);
        } else {
            payload.extend_from_slice(&data[child.box_range()]);
        }
    }
    make_box(parent.kind, &payload)
}

fn hdr_description(source: &Movie<'_>, donor: &Movie<'_>) -> Result<Vec<u8>> {
    let src_ext = source.sample_entry_children()?;
    let dst_ext = donor.sample_entry_children()?;
    let profile = parse_hvcc_profile(&donor.data[required(&dst_ext, b"hvcC")?.payload_range()])?;
    let colour = &donor.data[required(&dst_ext, b"colr")?.payload_range()];
    if profile.general_profile_idc != 2
        || profile.luma_bit_depth != 10
        || profile.chroma_bit_depth != 10
        || !matches!(colour.get(..4), Some(b"nclc" | b"nclx"))
        || colour.get(4..10) != Some(&[0, 9, 0, 18, 0, 9])
    {
        return Err(invalid(
            "encoder must return HEVC Main 10 with BT.2020 HLG colour",
        ));
    }
    let mut payload = donor.data[donor.entry.data_start..donor.entry.data_start + 78].to_vec();
    for child in &dst_ext {
        if !matches!(child.kind.as_bytes(), b"clap" | b"pasp") {
            payload.extend_from_slice(&donor.data[child.box_range()]);
        }
    }
    for name in [b"clap", b"pasp"] {
        if let Some(child) = optional(&src_ext, name)? {
            payload.extend_from_slice(&source.data[child.box_range()]);
        }
    }
    let stsd = required(&donor.tables, b"stsd")?;
    atom(
        b"stsd",
        &[
            &donor.data[stsd.data_start..donor.entry_start],
            &atom(b"hvc1", &payload)?,
        ]
        .concat(),
    )
}

fn relocated_offsets<'a>(
    donor: &'a Movie<'_>,
    first_byte: u64,
) -> Result<(&'a BoxHeader, Vec<u8>)> {
    let offset = match (
        optional(&donor.tables, b"stco")?,
        optional(&donor.tables, b"co64")?,
    ) {
        (Some(value), None) | (None, Some(value)) => value,
        _ => return Err(invalid("expected one donor chunk offset table")),
    };
    let mdat = required(&donor.top, b"mdat")?;
    let table = &donor.data[offset.payload_range()];
    let count = u32_at(table, 4)?;
    let stride = if offset.kind == four(b"stco") { 4 } else { 8 };
    let mut co64 = table[..8].to_vec();
    for word in words(table, 8, count, stride)?.chunks_exact(stride) {
        let old = if stride == 4 {
            u64::from(u32_at(word, 0)?)
        } else {
            u64::from_be_bytes(bytes(word, 0)?)
        };
        let within = old
            .checked_sub(mdat.data_start as u64)
            .filter(|_| old < mdat.data_end as u64)
            .ok_or_else(|| invalid("encoder chunk offset outside its mdat"))?;
        co64.extend_from_slice(&(first_byte + within).to_be_bytes());
    }
    Ok((offset, atom(b"co64", &co64)?))
}

/// Transplant encoder sample tables in place of the primary track. Original
/// side-track chunks stay at their existing offsets and retain every byte.
pub fn replace_live_hdr_primary(source: &[u8], donor: &[u8]) -> Result<Vec<u8>> {
    let src = Movie::read(source, None)?;
    let dst = Movie::read(donor, None)?;
    if src.dimensions()? != dst.dimensions()?
        || src.movie_scale != dst.movie_scale
        || src.media_scale != dst.media_scale
        || src.presentation()? != dst.presentation()?
        || src.edit()?.1 != dst.edit()?.1
    {
        return Err(invalid(
            "encoder changed coded dimensions or the exact primary PTS timeline",
        ));
    }

    let mut output = source[..src.moov.box_start].to_vec();
    if src.moov.data_end != source.len() {
        let mut padding = source[src.moov.box_range()].to_vec();
        padding[4..8].copy_from_slice(b"free");
        padding[src.moov.data_start - src.moov.box_start..].fill(0);
        output.extend(padding);
        output.extend_from_slice(&source[src.moov.data_end..]);
    }
    // Any zero-sized terminal mdat originally reached EOF. Give it its real
    // size before appending so it cannot also consume the new video.
    for mdat in src.top.iter().filter(|box_| box_.kind == four(b"mdat")) {
        if u32_at(source, mdat.box_start)? == 0 {
            let size = u32::try_from(mdat.size).map_err(|_| invalid("oversized terminal mdat"))?;
            output[mdat.box_start..mdat.box_start + 4].copy_from_slice(&size.to_be_bytes());
        }
    }
    let (offset, co64) = relocated_offsets(&dst, output.len() as u64 + 8)?;
    let data = &donor[required(&dst.top, b"mdat")?.payload_range()];
    if data.len() > (u32::MAX as usize) - 8 {
        return Err(invalid("encoded primary mdat exceeds 32-bit size"));
    }
    let stsd = hdr_description(&src, &dst)?;
    let tables = rebuild(donor, required(&dst.info, b"stbl")?, &dst.tables, |child| {
        Ok(if child.kind == four(b"stsd") {
            Some(stsd.clone())
        } else if child.box_start == offset.box_start {
            Some(co64.clone())
        } else {
            None
        })
    })?;
    let info = rebuild(source, required(&src.media, b"minf")?, &src.info, |child| {
        Ok((child.kind == four(b"stbl")).then(|| tables.clone()))
    })?;
    let donor_header = &donor[required(&dst.media, b"mdhd")?.box_range()];
    let media = rebuild(
        source,
        required(&src.track_children, b"mdia")?,
        &src.media,
        |child| {
            Ok(match child.kind.as_bytes() {
                b"mdhd" => Some(donor_header.to_vec()),
                b"minf" => Some(info.clone()),
                _ => None,
            })
        },
    )?;
    let donor_edit = optional(&dst.track_children, b"edts")?.map(|child| &donor[child.box_range()]);
    let mut track_data = Vec::new();
    for child in &src.track_children {
        if child.kind == four(b"mdia") {
            if let Some(edits) = donor_edit {
                track_data.extend_from_slice(edits);
            }
            track_data.extend_from_slice(&media);
        } else if child.kind != four(b"edts") {
            track_data.extend_from_slice(&source[child.box_range()]);
        }
    }
    let track = atom(b"trak", &track_data)?;
    let moov = rebuild(source, &src.moov, &src.header, |child| {
        Ok((child.box_start == src.track.box_start).then(|| track.clone()))
    })?;
    output.extend(atom(b"mdat", data)?);
    output.extend(moov);
    let published = Movie::read(&output, Some(src.track_id))?;
    if published.presentation()? != src.presentation()? {
        return Err(invalid(
            "replacement movie did not preserve primary presentation timestamps",
        ));
    }
    Ok(output)
}

/// Transplant a Mode B re-encoded styled primary video track (`hvc1` or `avc1`)
/// into a canonical Live Photo MOV (whose original primary track may be `hvc1`
/// or `avc1`, with or without an `edts` atom), preserving exact dimensions,
/// frame count, `tkhd`/`tapt`/`clap`/`pasp`, audio, and `still-image-time`.
pub fn replace_live_styled_primary(source: &[u8], donor: &[u8]) -> Result<Vec<u8>> {
    let src = Movie::read_any_video(source, None)?;
    let dst = Movie::read_any_video(donor, None)?;
    let (src_count, _) = src.sizes()?;
    let (dst_count, _) = dst.sizes()?;
    if src.dimensions()? != dst.dimensions()? || src_count != dst_count {
        return Err(invalid(
            "Mode B styled primary video changed coded dimensions or frame count",
        ));
    }

    let mut output = source[..src.moov.box_start].to_vec();
    if src.moov.data_end != source.len() {
        let mut padding = source[src.moov.box_range()].to_vec();
        padding[4..8].copy_from_slice(b"free");
        padding[src.moov.data_start - src.moov.box_start..].fill(0);
        output.extend(padding);
        output.extend_from_slice(&source[src.moov.data_end..]);
    }
    for mdat in src.top.iter().filter(|box_| box_.kind == four(b"mdat")) {
        if u32_at(source, mdat.box_start)? == 0 {
            let size = u32::try_from(mdat.size).map_err(|_| invalid("oversized terminal mdat"))?;
            output[mdat.box_start..mdat.box_start + 4].copy_from_slice(&size.to_be_bytes());
        }
    }
    let (offset, co64) = relocated_offsets(&dst, output.len() as u64 + 8)?;
    let data = &donor[required(&dst.top, b"mdat")?.payload_range()];
    if data.len() > (u32::MAX as usize) - 8 {
        return Err(invalid("encoded primary mdat exceeds 32-bit size"));
    }

    let src_ext = src.sample_entry_children()?;
    let dst_ext = dst.sample_entry_children()?;
    let mut entry_payload = donor[dst.entry.data_start..dst.entry.data_start + 78].to_vec();
    for child in &dst_ext {
        if !matches!(child.kind.as_bytes(), b"clap" | b"pasp") {
            entry_payload.extend_from_slice(&donor[child.box_range()]);
        }
    }
    for name in [b"clap", b"pasp"] {
        if let Some(child) = optional(&src_ext, name)? {
            entry_payload.extend_from_slice(&source[child.box_range()]);
        }
    }
    let dst_stsd = required(&dst.tables, b"stsd")?;
    let stsd = atom(
        b"stsd",
        &[
            &donor[dst_stsd.data_start..dst.entry_start],
            &make_box(dst.entry.kind, &entry_payload)?,
        ]
        .concat(),
    )?;

    let tables = rebuild(donor, required(&dst.info, b"stbl")?, &dst.tables, |child| {
        Ok(if child.kind == four(b"stsd") {
            Some(stsd.clone())
        } else if child.box_start == offset.box_start {
            Some(co64.clone())
        } else {
            None
        })
    })?;
    let info = rebuild(source, required(&src.media, b"minf")?, &src.info, |child| {
        Ok((child.kind == four(b"stbl")).then(|| tables.clone()))
    })?;
    let donor_header = &donor[required(&dst.media, b"mdhd")?.box_range()];
    let media = rebuild(
        source,
        required(&src.track_children, b"mdia")?,
        &src.media,
        |child| {
            Ok(match child.kind.as_bytes() {
                b"mdhd" => Some(donor_header.to_vec()),
                b"minf" => Some(info.clone()),
                _ => None,
            })
        },
    )?;
    let donor_edit = optional(&dst.track_children, b"edts")?.map(|child| &donor[child.box_range()]);
    let mut track_data = Vec::new();
    for child in &src.track_children {
        if child.kind == four(b"mdia") {
            if let Some(edits) = donor_edit {
                track_data.extend_from_slice(edits);
            }
            track_data.extend_from_slice(&media);
        } else if child.kind != four(b"edts") {
            track_data.extend_from_slice(&source[child.box_range()]);
        }
    }
    let track = atom(b"trak", &track_data)?;
    let moov = rebuild(source, &src.moov, &src.header, |child| {
        Ok((child.box_start == src.track.box_start).then(|| track.clone()))
    })?;
    output.extend(atom(b"mdat", data)?);
    output.extend(moov);
    let _ = Movie::read_any_video(&output, Some(src.track_id))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        atom(kind, &parts.concat()).unwrap()
    }

    fn table(kind: &[u8; 4], values: &[u32]) -> Vec<u8> {
        boxed(
            kind,
            &[&values
                .iter()
                .flat_map(|n| n.to_be_bytes())
                .collect::<Vec<_>>()],
        )
    }

    fn fixture(encoder: bool, second_duration: u32) -> Vec<u8> {
        let ftyp = boxed(b"ftyp", &[b"qt  \0\0\0\0qt  "]);
        let data_start = (ftyp.len() + 8) as u32;
        let mdat = boxed(b"mdat", &[if encoder { b"abcdeFG" } else { b"sdrold!" }]);
        let header_times = [600u32.to_be_bytes(), (40 + second_duration).to_be_bytes()].concat();
        let mdhd = boxed(b"mdhd", &[&[0; 12], &header_times, &[0; 4]]);
        let handler = boxed(b"hdlr", &[&[0; 8], b"vide"]);
        let mut tkhd = [0u8; 84];
        tkhd[3] = 3;
        tkhd[7] = 113;
        tkhd[15] = 1;
        // Non-identity matrix/translation values must survive bit for bit.
        tkhd[42..58].copy_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0x12, 0xff, 0xff, 1, 0, 0, 0, 1, 0]);
        let tkhd = boxed(b"tkhd", &[&tkhd]);
        let tapt = boxed(
            b"tapt",
            &[&boxed(b"clef", &[&[19; 12]]), &boxed(b"enof", &[&[23; 12]])],
        );
        let mut entry = [0; 78];
        entry[7] = 1;
        entry[24..26].copy_from_slice(&1920u16.to_be_bytes());
        entry[26..28].copy_from_slice(&1440u16.to_be_bytes());
        let mut hvcc = [0; 23];
        hvcc[0] = 1;
        hvcc[1] = if encoder { 2 } else { 1 };
        hvcc[16] = 1;
        hvcc[17] = if encoder { 2 } else { 0 };
        hvcc[18] = hvcc[17];
        let hvcc = boxed(b"hvcC", &[&hvcc]);
        let c = if encoder {
            [0, 9, 0, 18, 0, 9]
        } else {
            [0, 12, 0, 1, 0, 6]
        };
        let colr = boxed(b"colr", &[b"nclc", &c]);
        let clap = table(b"clap", &[1744, 1, 1308, 1, 0, 1, 0, 1]);
        let entry = if encoder {
            boxed(b"hvc1", &[&entry, &hvcc, &colr])
        } else {
            boxed(b"hvc1", &[&entry, &hvcc, &colr, &clap, &[0; 4]])
        };
        let stsd = boxed(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &entry]);
        let stts = table(b"stts", &[0, 3, 1, 20, 1, second_duration, 1, 20]);
        let ctts = table(b"ctts", &[0, 3, 1, 0, 1, 20, 1, (-20i32) as u32]);
        let cslg = table(b"cslg", &[0, 20, (-20i32) as u32, 20, 0, 60]);
        let stsz = table(b"stsz", &[0, 0, 3, 1, 2, 2]);
        let stsc = table(b"stsc", &[0, 1, 1, 3, 1]);
        let stco = table(b"stco", &[0, 1, data_start]);
        let mut tables: Vec<&[u8]> = vec![&stsd, &stts, &stsz, &stsc, &stco];
        if !encoder {
            tables.extend([ctts.as_slice(), cslg.as_slice()]);
        }
        let minf = boxed(b"minf", &[&boxed(b"stbl", &tables)]);
        let media = boxed(b"mdia", &[&mdhd, &handler, &minf]);
        let track = boxed(b"trak", &[&tkhd, &tapt, &media]);
        let mvhd = boxed(b"mvhd", &[&[0; 12], &header_times]);
        let metadata = boxed(b"meta", &[b"captured Live Photo keys"]);
        let other = if encoder {
            Vec::new()
        } else {
            let mut header = [0; 84];
            header[15] = 5;
            let side_tkhd = boxed(b"tkhd", &[&header]);
            let side_handler = boxed(b"hdlr", &[&[0; 8], b"meta"]);
            let side_offsets = table(b"stco", &[0, 1, data_start + 5]);
            let side_sizes = table(b"stsz", &[0, 2, 1]);
            let side_times = table(b"stts", &[0, 1, 1, 60]);
            let side_tables = boxed(b"stbl", &[&side_offsets, &side_sizes, &side_times]);
            let side_info = boxed(b"minf", &[&side_tables]);
            let side_media = boxed(b"mdia", &[&mdhd, &side_handler, &side_info]);
            boxed(b"trak", &[&side_tkhd, &side_media])
        };
        let moov = boxed(b"moov", &[&mvhd, &track, &other, &metadata]);
        [ftyp, mdat, moov].concat()
    }

    #[test]
    fn replaces_reordered_primary_and_preserves_geometry_and_side_samples() {
        let input = fixture(false, 20);
        let donor = fixture(true, 20);
        let output = replace_live_hdr_primary(&input, &donor).unwrap();
        let source = Movie::read(&input, None).unwrap();
        let encoded = Movie::read(&output, None).unwrap();
        let facts = live_hdr_primary(&output).unwrap();
        assert_eq!((facts.width, facts.height), (1920, 1440));
        assert_eq!(facts.presentation_ticks, [0, 20, 40]);
        for name in [b"tkhd", b"tapt"] {
            assert_eq!(
                &input[required(&source.track_children, name).unwrap().box_range()],
                &output[required(&encoded.track_children, name).unwrap().box_range()]
            );
        }
        let (a, b) = (
            source.sample_entry_children().unwrap(),
            encoded.sample_entry_children().unwrap(),
        );
        assert_eq!(
            &input[required(&a, b"clap").unwrap().box_range()],
            &output[required(&b, b"clap").unwrap().box_range()]
        );
        let side = |movie: &Movie| {
            movie
                .header
                .iter()
                .filter(|b| b.kind == four(b"trak"))
                .nth(1)
                .unwrap()
                .box_range()
        };
        assert_eq!(&input[side(&source)], &output[side(&encoded)]);
        let source_samples = required(&source.top, b"mdat").unwrap().payload_range();
        assert_eq!(&output[source_samples.end - 2..source_samples.end], b"d!");
        let primary_mdat = encoded
            .top
            .iter()
            .filter(|b| b.kind == four(b"mdat"))
            .nth(1)
            .unwrap();
        assert_eq!(&output[primary_mdat.payload_range()], b"abcdeFG");
        let offsets = &output[required(&encoded.tables, b"co64").unwrap().payload_range()];
        assert_eq!(
            u64::from_be_bytes(bytes(offsets, 8).unwrap()),
            primary_mdat.data_start as u64
        );
        assert_eq!(
            &input[required(&source.header, b"meta").unwrap().box_range()],
            &output[required(&encoded.header, b"meta").unwrap().box_range()]
        );
    }

    #[test]
    fn rejects_an_encoder_timeline_change() {
        let error = replace_live_hdr_primary(&fixture(false, 20), &fixture(true, 21)).unwrap_err();
        assert!(error.to_string().contains("exact primary PTS timeline"));
    }
}
