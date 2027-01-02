use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use xdremux_engine::{
    apple_live_apply_portable_style, AppleLiveFaceAttitude, AppleLiveStyleApplyParams,
};
use xdremux_format::{parse_hvcc_profile, ChromaSampling};
use xdremux_motion_photo::{
    add_apple_live_style_tracks_with_options, auxiliary_hvc1_sample_entry,
    replace_live_styled_primary, AppleLiveStyleAac, AppleLiveStyleAuxTrack, AppleLiveStyleFrames,
    AppleLiveStyleMovieOptions, PERSON_MATTE_VIDEO_TAG, SKIN_MATTE_VIDEO_TAG, SKY_MATTE_VIDEO_TAG,
    SMART_STYLE_DELTA_MAP_TAG,
};

use crate::apple_adapter::{AppleAdapterClient, AppleVideoTime, AppleVideoToolboxMain10Encode};
use crate::apple_styles::{build_live_still, scene_rgb_from_native, single_idr_payload};
use crate::live_styles_shared::{
    compute_live_style_clip, reconstruct_still_hdr_anchor, LiveRawMattes,
};
use crate::{PortableRuntime, Result, RuntimeError};

const STYLES: &str = "Live Photo Styles";
const STYLE_LUT_DIM: usize = 17;

struct PhaseTrace(Option<std::time::Instant>);

impl PhaseTrace {
    fn new() -> Self {
        Self(
            (std::env::var_os("XDREMUX_TRACE_LIVE_STYLES").as_deref()
                == Some(std::ffi::OsStr::new("1")))
            .then(std::time::Instant::now),
        )
    }

    fn mark(&self, stage: &str) {
        if let Some(start) = self.0 {
            eprintln!("live-styles +{:.3}s {stage}", start.elapsed().as_secs_f64());
        }
    }
}

pub(super) fn build_pair(
    runtime: &PortableRuntime,
    executable: &Path,
    still: &[u8],
    movie: &[u8],
    apply_style: Option<AppleLiveStyleApplyParams>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let staging = tempfile::Builder::new()
        .prefix("xdremux-live-styles-")
        .tempdir()
        .map_err(|error| RuntimeError::external(STYLES, error))?;
    let adapter = AppleAdapterClient::new(executable.to_path_buf());
    let trace = PhaseTrace::new();
    let movie = build_movie(&adapter, still, movie, apply_style, staging.path(), &trace)?;
    trace.mark("begin still-cover Styles");
    let still = build_live_still(runtime, &adapter, still, staging.path())?;
    trace.mark("finished still-cover Styles");
    Ok((still, movie))
}

fn read_concatenated_l8(
    path: &Path,
    frame_count: usize,
    frame_bytes: usize,
) -> Result<Vec<Vec<u8>>> {
    let expected = frame_bytes
        .checked_mul(frame_count)
        .ok_or_else(|| RuntimeError::new(STYLES, "semantic matte size overflows"))?;
    let raw = fs::read(path).map_err(|error| RuntimeError::external(STYLES, error))?;
    if raw.len() != expected {
        return Err(RuntimeError::new(
            STYLES,
            format!(
                "semantic matte buffer {} has {} bytes; expected {expected}",
                path.display(),
                raw.len()
            ),
        ));
    }
    Ok(raw
        .chunks_exact(frame_bytes)
        .map(|chunk| chunk.to_vec())
        .collect())
}

fn encode_main10_rgb16_sequence(
    adapter: &AppleAdapterClient,
    staging: &Path,
    stem: &str,
    width: u32,
    height: u32,
    frames: &[Vec<u16>],
    quality: f64,
) -> Result<(Vec<u8>, Vec<Vec<u8>>)> {
    let log_path = staging.join(format!("{stem}.rgb16"));
    let mut writer = BufWriter::new(
        File::create(&log_path).map_err(|error| RuntimeError::external(STYLES, error))?,
    );
    for frame in frames {
        for &code in frame {
            writer
                .write_all(&code.to_le_bytes())
                .map_err(|error| RuntimeError::external(STYLES, error))?;
        }
    }
    writer
        .flush()
        .map_err(|error| RuntimeError::external(STYLES, error))?;

    let annex_b_path = staging.join(format!("{stem}.hevc"));
    let hvcc_path = staging.join(format!("{stem}.hvcc"));
    let facts = adapter.videotoolbox_encode_main10(&AppleVideoToolboxMain10Encode {
        input: &log_path,
        output_annex_b: &annex_b_path,
        output_hvcc: &hvcc_path,
        width,
        height,
        bytes_per_row: width * 6,
        component_bits: 16,
        quality,
        frame_count: Some(frames.len()),
    })?;
    let annex_b = fs::read(annex_b_path).map_err(|error| RuntimeError::external(STYLES, error))?;
    let hvcc = fs::read(hvcc_path).map_err(|error| RuntimeError::external(STYLES, error))?;
    let profile =
        parse_hvcc_profile(&hvcc).map_err(|error| RuntimeError::external(STYLES, error))?;
    if profile.chroma_sampling != ChromaSampling::Yuv420
        || profile.luma_bit_depth != 10
        || profile.chroma_bit_depth != 10
        || hvcc.len() != facts.hvcc_length
        || annex_b.len() != facts.annex_b_length
    {
        return Err(RuntimeError::new(
            STYLES,
            "codec output is not the required Main10 4:2:0 sequence",
        ));
    }
    let samples = split_idr_samples(&annex_b, facts.frame_lengths.as_deref())?;
    Ok((hvcc, samples))
}

fn encode_l8_matte_sequence(
    adapter: &AppleAdapterClient,
    staging: &Path,
    stem: &str,
    width: u32,
    height: u32,
    frames: &[Vec<u8>],
) -> Result<(Vec<u8>, Vec<Vec<u8>>)> {
    let raw_path = staging.join(format!("{stem}.l8"));
    let mut writer = BufWriter::new(
        File::create(&raw_path).map_err(|error| RuntimeError::external(STYLES, error))?,
    );
    for frame in frames {
        writer
            .write_all(frame)
            .map_err(|error| RuntimeError::external(STYLES, error))?;
    }
    writer
        .flush()
        .map_err(|error| RuntimeError::external(STYLES, error))?;

    let annex_b_path = staging.join(format!("{stem}.hevc"));
    let hvcc_path = staging.join(format!("{stem}.hvcc"));
    let facts = adapter.videotoolbox_encode_l8(&AppleVideoToolboxMain10Encode {
        input: &raw_path,
        output_annex_b: &annex_b_path,
        output_hvcc: &hvcc_path,
        width,
        height,
        bytes_per_row: width,
        component_bits: 8,
        quality: 0.85,
        frame_count: Some(frames.len()),
    })?;
    let annex_b = fs::read(annex_b_path).map_err(|error| RuntimeError::external(STYLES, error))?;
    let hvcc = fs::read(hvcc_path).map_err(|error| RuntimeError::external(STYLES, error))?;
    let profile =
        parse_hvcc_profile(&hvcc).map_err(|error| RuntimeError::external(STYLES, error))?;
    if profile.chroma_sampling != ChromaSampling::Yuv420
        || profile.luma_bit_depth != 8
        || hvcc.len() != facts.hvcc_length
        || annex_b.len() != facts.annex_b_length
    {
        return Err(RuntimeError::new(
            STYLES,
            "codec output is not the required 8-bit 4:2:0 semantic matte sequence",
        ));
    }
    let samples = split_idr_samples(&annex_b, facts.frame_lengths.as_deref())?;
    Ok((hvcc, samples))
}

fn split_idr_samples(annex_b: &[u8], frame_lengths: Option<&[usize]>) -> Result<Vec<Vec<u8>>> {
    let lengths =
        frame_lengths.ok_or_else(|| RuntimeError::new(STYLES, "missing encoded frame lengths"))?;
    let mut remaining = annex_b;
    let mut samples = Vec::with_capacity(lengths.len());
    for &length in lengths {
        let (packet, rest) = remaining.split_at_checked(length).ok_or_else(|| {
            RuntimeError::new(STYLES, "encoded frame extends beyond its resource")
        })?;
        samples.push(single_idr_payload(packet)?);
        remaining = rest;
    }
    if !remaining.is_empty() {
        return Err(RuntimeError::new(
            STYLES,
            "unaccounted encoded video samples",
        ));
    }
    Ok(samples)
}

/// Build a `STYLE_LUT_DIM^3` RGBAf32 3D LUT in BT.2100 HLG signal space `[0, 1]`
/// owned by Rust's `apple_live_apply_portable_style` for Core Image
/// `CIColorCubeWithColorSpace`, preserving full 1000-nit HDR headroom.
fn build_mode_b_color_cube_rgba_f32(params: AppleLiveStyleApplyParams) -> Result<Vec<u8>> {
    let dim = STYLE_LUT_DIM;
    let mut linear_grid = Vec::with_capacity(dim * dim * dim * 3);
    // CIColorCube order: R varies fastest, then G, then B.
    for bi in 0..dim {
        let b = xdremux_hdr::decode_hlg(bi as f64 / (dim - 1) as f64)
            .map_err(|error| RuntimeError::external(STYLES, error))? as f32
            * 12.0;
        for gi in 0..dim {
            let g = xdremux_hdr::decode_hlg(gi as f64 / (dim - 1) as f64)
                .map_err(|error| RuntimeError::external(STYLES, error))? as f32
                * 12.0;
            for ri in 0..dim {
                let r = xdremux_hdr::decode_hlg(ri as f64 / (dim - 1) as f64)
                    .map_err(|error| RuntimeError::external(STYLES, error))?
                    as f32
                    * 12.0;
                linear_grid.extend_from_slice(&[r, g, b]);
            }
        }
    }
    let styled = apple_live_apply_portable_style(&linear_grid, dim * dim, dim, params)
        .map_err(|error| RuntimeError::external(STYLES, error))?;
    let mut bytes = Vec::with_capacity(dim * dim * dim * 16);
    for px in styled.as_chunks::<3>().0 {
        for &c in px {
            let hlg = xdremux_hdr::encode_hlg((f64::from(c) / 12.0).clamp(0.0, 1.0))
                .map_err(|error| RuntimeError::external(STYLES, error))?
                as f32;
            bytes.extend_from_slice(&hlg.clamp(0.0, 1.0).to_le_bytes());
        }
        bytes.extend_from_slice(&1.0_f32.to_le_bytes());
    }
    Ok(bytes)
}

fn build_movie(
    adapter: &AppleAdapterClient,
    still: &[u8],
    movie: &[u8],
    apply_style: Option<AppleLiveStyleApplyParams>,
    staging: &Path,
    trace: &PhaseTrace,
) -> Result<Vec<u8>> {
    let movie_path = staging.join("source.mov");
    fs::write(&movie_path, movie).map_err(|error| RuntimeError::external(STYLES, error))?;
    let scene_path = staging.join("frames.rgba-f32");
    let matte_dir = staging.join("mattes");
    trace.mark("begin video decode and Vision observation");
    let video = adapter.observe_live_style_video(&movie_path, &scene_path, Some(&matte_dir))?;
    if let Some(seconds) = video.vision_seconds {
        let breakdown = video
            .vision_request_seconds
            .as_ref()
            .filter(|m| !m.is_empty())
            .map(|m| {
                let parts: Vec<String> = m.iter().map(|(k, v)| format!("{k}={v:.3}s")).collect();
                format!(" ({})", parts.join(", "))
            })
            .unwrap_or_default();
        trace.mark(&format!(
            "observed {} frames, including {seconds:.3}s in Vision{breakdown}",
            video.frames.len()
        ));
    }
    let (timescale, boundaries) = normalize_times(&video.frames, video.end)?;
    let width =
        usize::try_from(video.width).map_err(|error| RuntimeError::external(STYLES, error))?;
    let height =
        usize::try_from(video.height).map_err(|error| RuntimeError::external(STYLES, error))?;
    if !(2..=128).contains(&width)
        || !(2..=128).contains(&height)
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return Err(RuntimeError::new(
            STYLES,
            "unexpected linear video observation dimensions",
        ));
    }
    let frame_count = video.frames.len();
    let frame_size = width * height * 16;
    let expected_size = frame_size
        .checked_mul(frame_count)
        .ok_or_else(|| RuntimeError::new(STYLES, "linear video size overflows"))?;
    let scene = File::open(&scene_path).map_err(|error| RuntimeError::external(STYLES, error))?;
    if scene
        .metadata()
        .map_err(|error| RuntimeError::external(STYLES, error))?
        .len()
        != expected_size as u64
    {
        return Err(RuntimeError::new(
            STYLES,
            "decoded frames do not match their timestamps",
        ));
    }
    let mut scene = BufReader::new(scene);
    let mut bytes = vec![0; frame_size];
    let mut video_frames = Vec::with_capacity(frame_count);
    for _ in 0..frame_count {
        scene
            .read_exact(&mut bytes)
            .map_err(|error| RuntimeError::external(STYLES, error))?;
        let rgb = scene_rgb_from_native(&bytes, width, height)?;
        video_frames.push(rgb.samples);
    }

    // Read Vision per-frame Person, Skin, Sky semantic matte observations (P1).
    let matte_w = video
        .matte_width
        .ok_or_else(|| RuntimeError::new(STYLES, "adapter omitted semantic matte width"))?;
    let matte_h = video
        .matte_height
        .ok_or_else(|| RuntimeError::new(STYLES, "adapter omitted semantic matte height"))?;
    let mw = usize::try_from(matte_w).map_err(|error| RuntimeError::external(STYLES, error))?;
    let mh = usize::try_from(matte_h).map_err(|error| RuntimeError::external(STYLES, error))?;
    let matte_frame_bytes = mw
        .checked_mul(mh)
        .ok_or_else(|| RuntimeError::new(STYLES, "semantic matte dimensions overflow"))?;
    let person_path = video
        .person_matte_path
        .as_deref()
        .ok_or_else(|| RuntimeError::new(STYLES, "adapter omitted person matte path"))?;
    let skin_path = video
        .skin_matte_path
        .as_deref()
        .ok_or_else(|| RuntimeError::new(STYLES, "adapter omitted skin matte path"))?;
    let sky_path = video
        .sky_matte_path
        .as_deref()
        .ok_or_else(|| RuntimeError::new(STYLES, "adapter omitted sky matte path"))?;
    let raw_mattes = LiveRawMattes {
        width: mw,
        height: mh,
        person: read_concatenated_l8(Path::new(person_path), frame_count, matte_frame_bytes)?,
        skin: read_concatenated_l8(Path::new(skin_path), frame_count, matte_frame_bytes)?,
        sky: read_concatenated_l8(Path::new(sky_path), frame_count, matte_frame_bytes)?,
    };

    // Map per-frame observed Vision face poses into Rust engine face attitudes (P4).
    let per_frame_faces: Vec<Vec<AppleLiveFaceAttitude>> = match video.faces {
        Some(all) if all.len() == frame_count => all
            .into_iter()
            .map(|frame_faces| {
                frame_faces
                    .into_iter()
                    .map(|f| AppleLiveFaceAttitude {
                        bbox_xywh: f.bbox_xywh,
                        confidence: f.confidence,
                        pitch_deg: f.pitch_deg,
                        yaw_deg: f.yaw_deg,
                        roll_deg: f.roll_deg,
                    })
                    .collect()
            })
            .collect(),
        _ => vec![Vec::new(); frame_count],
    };

    // P2: Optional still-cover HDR luminance anchor aligned to still-image-time.
    trace.mark("begin still HDR anchor");
    let still_anchor = reconstruct_still_hdr_anchor(
        still,
        movie,
        timescale,
        &boundaries,
        (width, height),
        &video_frames,
    );

    // Run shared Rust P1–P5 pipeline.
    trace.mark("begin Rust scene and style computation");
    let computed = compute_live_style_clip(
        &video_frames,
        (width, height),
        &raw_mattes,
        &per_frame_faces,
        still_anchor.as_ref(),
        apply_style,
        None,
    )?;

    // Encode 10-bit Main10 Linear Thumbnail frames via VideoToolbox.
    trace.mark("begin Main10 Linear Thumbnail encode");
    let (thumb_hvcc, thumbnails) = encode_main10_rgb16_sequence(
        adapter,
        staging,
        "linear-thumb",
        video.width,
        video.height,
        &computed.thumbnail_rgb16,
        0.85,
    )?;

    // Encode 8-bit 4:2:0 stabilized Person, Skin, Sky semantic matte tracks (P1).
    trace.mark("begin person matte encode");
    let (person_hvcc, person_samples) = encode_l8_matte_sequence(
        adapter,
        staging,
        "matte-person",
        matte_w,
        matte_h,
        &computed.stabilized_person,
    )?;
    trace.mark("begin skin matte encode");
    let (skin_hvcc, skin_samples) = encode_l8_matte_sequence(
        adapter,
        staging,
        "matte-skin",
        matte_w,
        matte_h,
        &computed.stabilized_skin,
    )?;
    trace.mark("begin sky matte encode");
    let (sky_hvcc, sky_samples) = encode_l8_matte_sequence(
        adapter,
        staging,
        "matte-sky",
        matte_w,
        matte_h,
        &computed.stabilized_sky,
    )?;

    let person_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &person_hvcc, None, None)
            .map_err(|error| RuntimeError::external(STYLES, error))?;
    let skin_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &skin_hvcc, None, None)
            .map_err(|error| RuntimeError::external(STYLES, error))?;
    let sky_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &sky_hvcc, None, None)
            .map_err(|error| RuntimeError::external(STYLES, error))?;

    // Optional Mode B (P5): encode StyleDeltaMap auxiliary track and re-encode
    // styled primary video via Rust-computed 3D LUT + VideoToolbox HLG donor.
    let mut delta_holder: Option<(Vec<u8>, Vec<Vec<u8>>)> = None;
    let mut base_movie: Vec<u8> = movie.to_vec();
    if let (Some(params), Some(delta_frames)) = (apply_style, computed.delta_rgb16.as_ref()) {
        trace.mark("begin Mode B Delta encode");
        let (delta_hvcc, delta_samples) = encode_main10_rgb16_sequence(
            adapter,
            staging,
            "style-delta",
            video.width,
            video.height,
            delta_frames,
            0.90,
        )?;
        let delta_entry = auxiliary_hvc1_sample_entry(
            video.width as u16,
            video.height as u16,
            &delta_hvcc,
            Some((9, 1, 9)),
            None,
        )
        .map_err(|error| RuntimeError::external(STYLES, error))?;
        delta_holder = Some((delta_entry, delta_samples));

        // Re-encode styled primary video via Rust-owned 3D LUT -> donor MOV,
        // then transplant primary video while preserving exact PTS & audio.
        let lut_bytes = build_mode_b_color_cube_rgba_f32(params)?;
        let lut_path = staging.join("style-lut.rgba-f32");
        fs::write(&lut_path, &lut_bytes).map_err(|error| RuntimeError::external(STYLES, error))?;
        let donor_path = staging.join("styled-primary-donor.mov");
        trace.mark("begin Mode B primary HLG encode");
        adapter.apply_live_style_lut(&movie_path, &lut_path, &donor_path, STYLE_LUT_DIM as u32)?;
        let donor_bytes =
            fs::read(&donor_path).map_err(|error| RuntimeError::external(STYLES, error))?;
        base_movie = replace_live_styled_primary(movie, &donor_bytes)
            .map_err(|error| RuntimeError::external(STYLES, error))?;
    }

    let mut extra_tracks = vec![
        AppleLiveStyleAuxTrack {
            tag: PERSON_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &boundaries,
            sample_entry: &person_entry,
            samples: &person_samples,
        },
        AppleLiveStyleAuxTrack {
            tag: SKIN_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &boundaries,
            sample_entry: &skin_entry,
            samples: &skin_samples,
        },
        AppleLiveStyleAuxTrack {
            tag: SKY_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &boundaries,
            sample_entry: &sky_entry,
            samples: &sky_samples,
        },
    ];
    if let Some((ref delta_entry, ref delta_samples)) = delta_holder {
        extra_tracks.push(AppleLiveStyleAuxTrack {
            tag: SMART_STYLE_DELTA_MAP_TAG,
            width: video.width as u16,
            height: video.height as u16,
            boundaries: &boundaries,
            sample_entry: delta_entry,
            samples: delta_samples,
        });
    }

    let aac = video
        .aac
        .into_iter()
        .map(|format| AppleLiveStyleAac {
            track_id: format.track_id,
            frames_per_packet: format.frames_per_packet,
            channel_count: format.channel_count,
        })
        .collect::<Vec<_>>();
    let fallback_texture = computed
        .texture_properties
        .first()
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    trace.mark("begin MOV track assembly");
    add_apple_live_style_tracks_with_options(
        &base_movie,
        &AppleLiveStyleMovieOptions {
            frames: AppleLiveStyleFrames {
                track_id: video.track_id,
                timescale,
                boundaries: &boundaries,
                width: video.width as u16,
                height: video.height as u16,
                hvcc: &thumb_hvcc,
                thumbnail_samples: &thumbnails,
                style_properties: &computed.style_properties,
                texture_properties: fallback_texture,
                aac: &aac,
            },
            per_frame_texture_properties: &computed.texture_properties,
            extra_auxiliary_tracks: &extra_tracks,
            controls: computed.controls,
        },
    )
    .map_err(|error| RuntimeError::external(STYLES, error))
}

fn normalize_times(frames: &[AppleVideoTime], end: AppleVideoTime) -> Result<(u32, Vec<u64>)> {
    fn gcd(mut a: u32, mut b: u32) -> u32 {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    }
    let invalid = || {
        RuntimeError::new(
            STYLES,
            "video timestamps have no exact common positive timescale",
        )
    };
    let values = frames.iter().copied().chain(std::iter::once(end));
    let scale = values.clone().try_fold(1u32, |scale, timestamp| {
        if timestamp.timescale == 0 {
            return Err(invalid());
        }
        (scale / gcd(scale, timestamp.timescale))
            .checked_mul(timestamp.timescale)
            .ok_or_else(invalid)
    })?;
    let ticks = values
        .map(|time| {
            u64::try_from(time.value)
                .ok()
                .and_then(|value| value.checked_mul(u64::from(scale / time.timescale)))
                .ok_or_else(invalid)
        })
        .collect::<Result<_>>()?;
    Ok((scale, ticks))
}
