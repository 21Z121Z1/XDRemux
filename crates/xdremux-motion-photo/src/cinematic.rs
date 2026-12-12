//! Pending Cinematic version 5 with a single, explicit virtual lens and a
//! central AF region. No recorded subject, range, camera or sensor identity.
use super::{atom, bytes, four, optional, required, u32_at, words, Movie};
use crate::apple_style_movie::{handler, metadata_sample_entry, DerivedTrack};
use xdremux_format::isobmff::{parse_boxes, BoxHeader};
use xdremux_format::{FormatError, Result};

const UNKNOWN: u32 = (-1.0_f32).to_bits();
const FLOAT: u16 = 1;
const INTEGER: u16 = 2;
const FRAME_LIMIT: usize = 216_000;

fn invalid(message: &str) -> FormatError {
    FormatError::invalid("Cinematic MOV", message)
}

fn numbers(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn field(data: &mut Vec<u8>, tag: u16, kind: u16, value: u32) {
    data.extend(tag.to_be_bytes());
    data.extend(kind.to_be_bytes());
    data.extend(value.to_be_bytes());
}

fn global_metadata() -> Result<Vec<u8>> {
    let mut config = atom(b"vhdr", &atom(b"vhdr", &numbers(&[1, 1]))?)?;
    let mut render = numbers(&[2, 1]);
    field(&mut render, 1, INTEGER, 5);
    // Tags 2 and 3 identify capture hardware. Never substitute a device.
    field(&mut render, 4, INTEGER, 8);
    render.extend([0; 8]);
    config.extend(atom(b"rend", &atom(b"rend", &render)?)?);
    let mut focus = numbers(&[1, 1]);
    for tag in 1..=3 {
        field(&mut focus, tag, FLOAT, 0);
    }
    for tag in 4..=5 {
        field(&mut focus, tag, INTEGER, 30_000);
    }
    field(&mut focus, 6, FLOAT, 0.5f32.to_bits());
    config.extend(atom(b"cntg", &atom(b"cntg", &focus)?)?);
    let mut meta = handler(&[0; 4], b"mdta", b"")?;
    let mut keys = numbers(&[0, 1]);
    keys.extend(atom(b"mdta", b"com.apple.quicktime.cinematic-video")?);
    meta.extend(atom(b"keys", &keys)?);
    let mut value = vec![0; 8];
    value.extend(atom(b"cvid", &config)?);
    meta.extend(atom(
        b"ilst",
        &atom(&1u32.to_be_bytes(), &atom(b"data", &value)?)?,
    )?);
    atom(b"meta", &meta)
}

fn description() -> Result<Vec<u8>> {
    metadata_sample_entry(&[
        ("com.apple.quicktime.cinematic-video.cinematography", 0),
        ("com.apple.quicktime.cinematic-video.rendering", 0),
        ("com.apple.quicktime.aperture-float", 23),
        ("com.apple.quicktime.disparity-float", 23),
    ])
}

// The AF track and detection share the same 64-bit identifier. Group and
// distance are unknown. The region is a virtual control, not a face box.
fn center_frame(aperture: f32) -> Result<Vec<u8>> {
    let mut frame = vec![0; 4];
    frame.extend(atom(
        b"frmh",
        &numbers(&[
            0,
            16,
            1,
            16,
            1,
            u32::MAX,
            u32::MAX,
            aperture.to_bits(),
            UNKNOWN,
            UNKNOWN,
            0,
            0,
            0,
            0,
        ]),
    )?);
    let mut detections = vec![0; 4];
    detections.extend(atom(
        b"dtct",
        &numbers(&[
            0,
            16,
            1,
            u32::MAX,
            u32::MAX,
            100,
            UNKNOWN,
            0.4f32.to_bits(),
            0.4f32.to_bits(),
            0.2f32.to_bits(),
            0.2f32.to_bits(),
        ]),
    )?);
    frame.extend(atom(b"dtcs", &detections)?);
    atom(b"frme", &frame)
}

struct Lens {
    width: u16,
    height: u16,
    focal: f32,
    aperture: f32,
}

impl Lens {
    fn sample(&self, frame: &[u8], index: u32) -> Result<Vec<u8>> {
        let mut render = Vec::new();
        for (i, value) in [
            -1.0,
            self.aperture,
            self.focal,
            f32::from(self.width),
            f32::from(self.height),
            1.0,
            1.0,
        ]
        .into_iter()
        .enumerate()
        {
            field(&mut render, i as u16 + 1, FLOAT, value.to_bits());
        }
        // Neutral virtual rendering gains and read noise. These values never
        // populate capture metadata. The low-light blend weight must be finite.
        for (tag, value) in [(8, 1), (9, 1), (10, 0), (11, 0), (12, index)] {
            field(&mut render, tag, INTEGER, value);
        }
        field(&mut render, 13, FLOAT, 1.0f32.to_bits());
        let mut sample = atom(&1u32.to_be_bytes(), frame)?;
        sample.extend(atom(&2u32.to_be_bytes(), &atom(b"rend", &render)?)?);
        sample.extend(atom(&3u32.to_be_bytes(), &self.aperture.to_be_bytes())?);
        sample.extend(atom(&4u32.to_be_bytes(), &UNKNOWN.to_be_bytes())?);
        Ok(sample)
    }
}

// Verify each local chunk before carrying the original media forward.
// Rewriting a header must never turn a bogus offset into a reference to a
// newly appended sample. This profile supports one sample description.
fn check_chunks(data: &[u8], tables: &[BoxHeader], mdat: &BoxHeader) -> Result<()> {
    let offsets = match (optional(tables, b"stco")?, optional(tables, b"co64")?) {
        (Some(t), None) | (None, Some(t)) => t,
        _ => return Err(invalid("expected one chunk offset table")),
    };
    let stride = if offsets.kind == four(b"stco") { 4 } else { 8 };
    let table = &data[offsets.payload_range()];
    let offsets = words(table, 8, u32_at(table, 4)?, stride)?;
    let runs = &data[required(tables, b"stsc")?.payload_range()];
    let mut runs = words(runs, 8, u32_at(runs, 4)?, 12)?
        .as_chunks::<12>()
        .0
        .iter()
        .map(|v| v.as_slice())
        .peekable();
    let sizes = &data[required(tables, b"stsz")?.payload_range()];
    let fixed = u32_at(sizes, 4)?;
    let count = u32_at(sizes, 8)?;
    let sizes = words(sizes, 12, if fixed == 0 { count } else { 0 }, 4)?;
    let mut sample = 0u32;
    let mut per_chunk = 0u32;
    let mut previous_end = mdat.data_start as u64;
    for (i, chunk) in offsets.chunks_exact(stride).enumerate() {
        if let Some(run) = runs.peek() {
            if u32_at(run, 0)? as usize == i + 1 {
                per_chunk = u32_at(run, 4)?;
                if u32_at(run, 8)? != 1 {
                    return Err(invalid("unexpected sample description index"));
                }
                runs.next();
            }
        }
        if per_chunk == 0 || per_chunk > count - sample {
            return Err(invalid("invalid chunk sample count"));
        }
        let offset = if stride == 4 {
            u64::from(u32_at(chunk, 0)?)
        } else {
            u64::from_be_bytes(bytes(chunk, 0)?)
        };
        if offset < previous_end {
            return Err(invalid("overlapping or out-of-order chunks"));
        }
        let size = if fixed == 0 {
            let mut sum = 0;
            for j in sample..sample + per_chunk {
                let size = u32_at(sizes, j as usize * 4)?;
                if size == 0 {
                    return Err(invalid("empty sample"));
                }
                sum += u64::from(size);
            }
            sum
        } else {
            u64::from(per_chunk) * u64::from(fixed)
        };
        previous_end = offset
            .checked_add(size)
            .filter(|&x| x <= mdat.data_end as u64)
            .ok_or_else(|| invalid("sample extent outside media data"))?;
        sample += per_chunk;
    }
    if sample != count || sample == 0 || runs.next().is_some() {
        return Err(invalid("incomplete chunk mapping"));
    }
    Ok(())
}

// Check the avcC array lengths and NAL unit types. Decoding the actual
// pictures remains the receiver's job.
fn check_avc_config(config: &[u8]) -> Result<()> {
    if config.len() < 7
        || config[0] != 1
        || !matches!(config[1], 66 | 77 | 100)
        || config[4] & 3 == 2
    {
        return Err(invalid("requires AVC Baseline, Main or High"));
    }
    let mut at = 5;
    for kind in [7, 8] {
        let count = bytes::<1>(config, at)?[0] & if kind == 7 { 31 } else { 255 };
        at += 1;
        if count == 0 {
            return Err(invalid("missing AVC parameter sets"));
        }
        for _ in 0..count {
            let len = usize::from(u16::from_be_bytes(bytes(config, at)?));
            at += 2;
            let nal = config
                .get(at..at + len)
                .ok_or_else(|| invalid("truncated AVC parameter set"))?;
            if nal.first().is_none_or(|b| b & 0x9f != kind)
                || (kind == 7 && nal.get(1..4) != Some(&config[1..4]))
            {
                return Err(invalid("inconsistent AVC parameter set"));
            }
            at += len;
        }
    }
    Ok(())
}

fn check_source(movie: &Movie<'_>) -> Result<u32> {
    let data = movie.data;
    required(&movie.top, b"ftyp")?;
    let mdat = required(&movie.top, b"mdat")?;
    if optional(&movie.header, b"meta")?.is_some()
        || optional(&movie.header, b"mvex")?.is_some()
        || u32_at(data, mdat.box_start)? == 0
    {
        return Err(invalid(
            "expected an ordinary unfragmented movie without movie-level meta",
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut audio = false;
    for track in movie.header.iter().filter(|a| a.kind == four(b"trak")) {
        let track = parse_boxes(data, track.payload_range())?;
        let tkhd = &data[required(&track, b"tkhd")?.payload_range()];
        let id = match tkhd.first() {
            Some(0) => u32_at(tkhd, 12)?,
            Some(1) => u32_at(tkhd, 20)?,
            _ => return Err(invalid("invalid track header")),
        };
        if id == 0 || !ids.insert(id) {
            return Err(invalid("zero or duplicate track ID"));
        }
        let media = parse_boxes(data, required(&track, b"mdia")?.payload_range())?;
        let hdlr = &data[required(&media, b"hdlr")?.payload_range()];
        if id != movie.track_id {
            if audio || hdlr.get(8..12) != Some(b"soun") {
                return Err(invalid("expected one video and at most one audio track"));
            }
            audio = true;
        }
        let info = parse_boxes(data, required(&media, b"minf")?.payload_range())?;
        let dinf = parse_boxes(data, required(&info, b"dinf")?.payload_range())?;
        let dref = required(&dinf, b"dref")?;
        let refs = parse_boxes(data, dref.data_start + 8..dref.data_end)?;
        if u32_at(&data[dref.payload_range()], 4)? != 1
            || refs.len() != 1
            || !matches!(refs[0].kind.as_bytes(), b"url " | b"alis")
            || data[refs[0].payload_range()] != [0, 0, 0, 1]
        {
            return Err(invalid("expected self-contained media"));
        }
        let tables = parse_boxes(data, required(&info, b"stbl")?.payload_range())?;
        let stsd = required(&tables, b"stsd")?;
        let entries = parse_boxes(data, stsd.data_start + 8..stsd.data_end)?;
        if u32_at(&data[stsd.payload_range()], 4)? != 1
            || entries.len() != 1
            || data[entries[0].payload_range()].get(6..8) != Some(&[0, 1])
            || (id != movie.track_id && entries[0].kind != four(b"mp4a"))
        {
            return Err(invalid("unsupported track sample description"));
        }
        check_chunks(data, &tables, mdat)?;
    }
    let ext = movie.sample_entry_children()?;
    let config = &data[required(&ext, b"avcC")?.payload_range()];
    check_avc_config(config)?;
    if let Some(pasp) = optional(&ext, b"pasp")? {
        let p = &data[pasp.payload_range()];
        if u32_at(p, 0)? == 0 || u32_at(p, 0)? != u32_at(p, 4)? {
            return Err(invalid("requires square pixels"));
        }
    }
    if let Some(colr) = optional(&ext, b"colr")? {
        let p = &data[colr.payload_range()];
        if !matches!(p.get(..4), Some(b"nclc" | b"nclx"))
            || !matches!(p.get(6..8), Some([0, 1 | 2 | 6 | 13]))
        {
            return Err(invalid("unsupported transfer function"));
        }
    }
    if optional(&ext, b"clap")?.is_some() || optional(&movie.track_children, b"tapt")?.is_some() {
        return Err(invalid("clean aperture transforms are unsupported"));
    }
    ids.last()
        .and_then(|id| id.checked_add(1))
        .ok_or_else(|| invalid("track ID overflow"))
}

fn timeline(movie: &Movie<'_>, tkhd: &[u8]) -> Result<Vec<u32>> {
    let (count, _) = movie.sizes()?;
    if count > FRAME_LIMIT {
        return Err(invalid("too many Cinematic frames"));
    }
    let (_, duration) = movie.edit()?;
    let (track_duration, matrix_at) = match tkhd.first() {
        Some(0) => (u64::from(u32_at(tkhd, 20)?), 40),
        Some(1) => (u64::from_be_bytes(bytes(tkhd, 28)?), 52),
        _ => return Err(invalid("invalid video track")),
    };
    let (w, h) = movie.dimensions()?;
    let geometry = numbers(&[
        65536,
        0,
        0,
        0,
        65536,
        0,
        0,
        0,
        1 << 30,
        u32::from(w) << 16,
        u32::from(h) << 16,
    ]);
    if tkhd.get(matrix_at..) != Some(geometry.as_slice()) || duration != track_duration {
        return Err(invalid("expected an untransformed full-frame video track"));
    }
    let end =
        u32::try_from(movie.media_duration).map_err(|_| invalid("media duration too large"))?;
    if u64::from(end) * u64::from(movie.movie_scale)
        != duration
            .checked_mul(u64::from(movie.media_scale))
            .ok_or_else(|| invalid("track duration overflow"))?
    {
        return Err(invalid("cropped or fractional movie edits are unsupported"));
    }
    let mut pts = movie.presentation()?;
    if pts.first() != Some(&0) || pts.last().is_none_or(|t| *t >= i64::from(end)) {
        return Err(invalid("video does not span the presentation edit"));
    }
    pts.push(i64::from(end));
    pts.windows(2)
        .map(|p| u32::try_from(p[1] - p[0]).map_err(|_| invalid("frame duration overflow")))
        .collect()
}

/// Append a center-focus pending track. The bitstream and source tracks stay
/// untouched. This proves structure only. Preprocessing belongs to the reader.
pub fn add_cinematic_center_focus(data: &[u8], focal: f32, aperture: f32) -> Result<Vec<u8>> {
    if !(1.0..=300.0).contains(&focal) || !(1.0..=64.0).contains(&aperture) {
        return Err(invalid("invalid virtual lens"));
    }
    let movie = Movie::read_video(data, None, b"avc1")?;
    let id = check_source(&movie)?;
    let header = &data[required(&movie.track_children, b"tkhd")?.payload_range()];
    let deltas = timeline(&movie, header)?;
    let (width, height) = movie.dimensions()?;
    let lens = Lens {
        width,
        height,
        focal,
        aperture,
    };
    let frame = center_frame(aperture)?;
    let mut samples = Vec::with_capacity(deltas.len() * 292);
    let mut sizes = Vec::with_capacity(deltas.len());
    for i in 0..deltas.len() {
        let sample = lens.sample(&frame, i as u32)?;
        sizes.push(sample.len() as u32);
        samples.extend(sample);
    }
    let mut output = data[..movie.moov.box_start].to_vec();
    if movie.moov.data_end != data.len() {
        // Preserve every original chunk offset in fast-start files.
        output.resize(movie.moov.data_end, 0);
        output[movie.moov.box_start..movie.moov.data_start]
            .copy_from_slice(&data[movie.moov.box_start..movie.moov.data_start]);
        output[movie.moov.box_start + 4..movie.moov.box_start + 8].copy_from_slice(b"free");
        output.extend_from_slice(&data[movie.moov.data_end..]);
    }
    let offset = output.len() as u64 + 8;
    let entry = description()?;
    let track = DerivedTrack {
        header,
        id,
        main_id: movie.track_id,
        timescale: movie.media_scale,
        canvas: None,
        deltas: &deltas,
    }
    .pack(&entry, &sizes, offset)?;
    let mut body = data[movie.moov.payload_range()].to_vec();
    let mvhd = required(&movie.header, b"mvhd")?;
    let payload = &data[mvhd.payload_range()];
    if !matches!(
        (payload.first(), payload.len()),
        (Some(0), 100) | (Some(1), 112)
    ) {
        return Err(invalid("invalid movie header length"));
    }
    let at = mvhd.data_end - movie.moov.data_start - 4;
    let next = u32_at(&body, at)?.max(
        id.checked_add(1)
            .ok_or_else(|| invalid("track ID overflow"))?,
    );
    body[at..at + 4].copy_from_slice(&next.to_be_bytes());
    let global = global_metadata()?;
    body.extend_from_slice(&global);
    body.extend_from_slice(&track);
    output.extend(atom(b"mdat", &samples)?);
    output.extend(atom(b"moov", &body)?);
    let read = Movie::read_video(&output, None, b"avc1")?;
    let added = read
        .header
        .last()
        .ok_or_else(|| invalid("missing metadata track"))?;
    let media = read
        .top
        .iter()
        .rev()
        .find(|a| a.kind == four(b"mdat"))
        .ok_or_else(|| invalid("missing metadata samples"))?;
    if read.presentation()? != movie.presentation()?
        || output[required(&read.header, b"meta")?.box_range()] != global
        || output[added.box_range()] != track
        || media.data_start as u64 != offset
        || output[media.payload_range()] != samples
    {
        return Err(invalid("Cinematic output did not round-trip"));
    }
    let boxes = parse_boxes(&output, added.payload_range())?;
    let media_boxes = parse_boxes(&output, required(&boxes, b"mdia")?.payload_range())?;
    let info = parse_boxes(&output, required(&media_boxes, b"minf")?.payload_range())?;
    let tables = parse_boxes(&output, required(&info, b"stbl")?.payload_range())?;
    check_chunks(&output, &tables, media)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn boxed(name: &[u8; 4], payload: Vec<u8>) -> Vec<u8> {
        atom(name, &payload).unwrap()
    }

    // Structural fixture. Three opaque video samples in decode order 0,2,1
    // have composition times 20,60,40. A single edit starts at media tick 20.
    fn movie(edit: u32, offset: u32) -> Vec<u8> {
        let ftyp = atom(b"ftyp", b"qt  \0\0\0\0qt  ").unwrap();
        let mut config = vec![0; 78];
        config[7] = 1;
        config[24..28].copy_from_slice(&[7, 128, 4, 56]);
        config.extend(
            atom(
                b"avcC",
                &[
                    1, 100, 0, 40, 255, 225, 0, 4, 0x67, 100, 0, 40, 1, 0, 1, 0x68,
                ],
            )
            .unwrap(),
        );
        let stsd = boxed(b"stsd", [numbers(&[0, 1]), boxed(b"avc1", config)].concat());
        let tables = boxed(
            b"stbl",
            [
                stsd,
                boxed(b"stts", numbers(&[0, 1, 3, 20])),
                boxed(b"ctts", numbers(&[0, 3, 1, 20, 1, 40, 1, 0])),
                boxed(b"stsc", numbers(&[0, 1, 1, 3, 1])),
                boxed(b"stsz", numbers(&[0, 2, 3])),
                boxed(b"stco", numbers(&[0, 1, offset])),
            ]
            .concat(),
        );
        let dref = boxed(
            b"dref",
            [numbers(&[0, 1]), boxed(b"url ", numbers(&[1]))].concat(),
        );
        let info = boxed(b"minf", [boxed(b"dinf", dref), tables].concat());
        let mdhd = boxed(b"mdhd", numbers(&[0, 0, 0, 600, 60, 0]));
        let mdia = boxed(
            b"mdia",
            [mdhd, handler(b"mhlr", b"vide", b"").unwrap(), info].concat(),
        );
        let edts = boxed(b"edts", boxed(b"elst", numbers(&[0, 1, 100, edit, 65536])));
        let track = boxed(
            b"tkhd",
            numbers(&[
                3,
                0,
                0,
                7,
                0,
                100,
                0,
                0,
                0,
                0,
                65536,
                0,
                0,
                0,
                65536,
                0,
                0,
                0,
                1 << 30,
                1920 << 16,
                1080 << 16,
            ]),
        );
        let mut header = numbers(&[0, 0, 0, 1000, 100]);
        header.resize(100, 0);
        let moov = boxed(
            b"moov",
            [
                boxed(b"mvhd", header),
                boxed(b"trak", [track, edts, mdia].concat()),
            ]
            .concat(),
        );
        [ftyp, atom(b"mdat", b"aabbcc").unwrap(), moov].concat()
    }

    #[test]
    fn b_frame_edit_is_applied_once_and_center_focus_omits_hardware() {
        let input = movie(20, 28);
        let out = add_cinematic_center_focus(&input, 35., 2.8).unwrap();
        let parsed = Movie::read_video(&out, None, b"avc1").unwrap();
        let mut mdats = parsed.top.iter().filter(|b| b.kind == four(b"mdat"));
        assert_eq!(&out[mdats.next().unwrap().payload_range()], b"aabbcc");
        let payload = &out[mdats.next().unwrap().payload_range()];
        assert_eq!(payload.len(), 3 * 292);
        for (i, sample) in payload.as_chunks::<292>().0.iter().enumerate() {
            let keys = parse_boxes(sample, 0..sample.len()).unwrap();
            assert_eq!(keys.len(), 4);
            let timed = &sample[keys[1].payload_range()];
            assert_eq!(timed.len(), 112);
            assert_eq!(&timed[4..8], b"rend");
            assert_eq!(u32_at(timed, 100).unwrap(), i as u32);
            assert_eq!(u32_at(timed, 104).unwrap(), 0x000d0001);
            assert_eq!(u32_at(timed, 108).unwrap(), 1f32.to_bits());
            assert_eq!(&sample[keys[3].payload_range()], &(-1f32).to_be_bytes());
        }
        let derived = parsed.header.last().unwrap();
        let child = parse_boxes(&out, derived.payload_range()).unwrap();
        assert!(optional(&child, b"edts").unwrap().is_none());
        let tab = out[derived.box_range()]
            .windows(4)
            .position(|s| s == b"stts")
            .unwrap()
            + derived.box_start;
        assert_eq!(&out[tab + 4..tab + 20], numbers(&[0, 1, 3, 20]));
        let global = out.windows(4).position(|s| s == b"cvid").unwrap() - 4;
        assert_eq!(u32_at(&out, global).unwrap(), 152);
        assert_eq!(u32_at(&out, global + 56).unwrap(), 0x00010002);
        assert_eq!(u32_at(&out, global + 64).unwrap(), 0x00040002);
        assert!(add_cinematic_center_focus(&out, 35., 2.8).is_err());
    }

    #[test]
    fn broken_parameter_sets_are_rejected_before_writing() {
        let input = movie(20, 28);
        let at = input.windows(4).position(|s| s == b"avcC").unwrap() + 4;
        for (i, byte) in [(7, 255), (8, 0x68), (12, 0), (14, 2), (15, 0x67)] {
            let mut damaged = input.clone();
            damaged[at + i] = byte;
            assert!(add_cinematic_center_focus(&damaged, 35., 2.8).is_err());
        }
    }

    #[test]
    fn reject_wrong_edit_invalid_lens_and_external_media_offsets() {
        assert!(add_cinematic_center_focus(&movie(0, 28), 35., 2.8).is_err());
        assert!(add_cinematic_center_focus(&movie(20, 29), 35., 2.8).is_err());
        assert!(add_cinematic_center_focus(&movie(20, 28), f32::NAN, 2.8).is_err());
        assert!(add_cinematic_center_focus(&movie(20, 28), 35., 0.).is_err());
    }
}
