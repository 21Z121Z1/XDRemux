//! Cross-platform Portable Live Photo Photographic Styles pipeline (P1–P5).
//!
//! Shares 100% of the Rust P1–P5 scene reconstruction, matte temporal
//! stabilization, decoupled exposure/base-gain/GTC calibration, per-frame
//! Texture face attitude metadata, and Mode B reverse Key 1 + StyleDeltaMap
//! learning (`live_styles_shared.rs`) with the macOS Apple Adapter path.
//!
//! Uses external `ffmpeg` ONLY for video frame decoding (fail-closed if
//! unavailable; and opt-in Mode B primary re-encoding) and encodes all
//! auxiliary HEVC tracks (10-bit Main10 Linear Thumbnail, 8-bit Person/Skin/Sky
//! semantic mattes, and Mode B 10-bit StyleDeltaMap) in-process via
//! `libheif` + `x265`.

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use xdremux_engine::{
    apple_live_apply_portable_style, apple_live_frame_style, apple_live_texture_metadata,
    AppleLiveFaceAttitude, AppleLiveFrameStyle, AppleLiveStyleApplyParams, TextureFaceObservation,
};
use xdremux_hdr::{decode_hlg, decode_srgb, encode_hlg, sdr_linear_to_bt2020};
use xdremux_metadata::SdrColorSpace;
use xdremux_motion_photo::{
    add_apple_live_style_tracks_with_options, auxiliary_hvc1_sample_entry, live_hlg_timeline,
    live_primary_video_timeline, replace_live_styled_primary, AppleLiveStyleAuxTrack,
    AppleLiveStyleFrames, AppleLiveStyleMovieOptions, LiveHlgTimeline, LivePrimaryVideoTimeline,
    PERSON_MATTE_VIDEO_TAG, SKIN_MATTE_VIDEO_TAG, SKY_MATTE_VIDEO_TAG, SMART_STYLE_DELTA_MAP_TAG,
};

use crate::apple_styles::resize_semantic_matte;
use crate::infer_client::PortableInferClient;
use crate::live_styles_shared::{
    compute_live_style_clip, reconstruct_still_hdr_anchor, LiveRawMattes,
};
use crate::portable_styles::{build_live_still_bytes, PortableStylesOptions};
use crate::{PortableRuntime, Result, RuntimeError};

const CONTEXT: &str = "portable Live Photo Styles";
const PORTABLE_LIVE_LOG_QUALITY: u8 = 85;
const PORTABLE_LIVE_MATTE_QUALITY: u8 = 85;
const PORTABLE_LIVE_DELTA_QUALITY: u8 = 90;

pub struct PortableLiveStyleGuides {
    pub timing: LiveHlgTimeline,
    pub frames: Vec<AppleLiveFrameStyle>,
    pub neutral_texture: Vec<u8>,
}

/// Input is tightly packed full-range RGB48LE, decoded from limited-range
/// BT.2020 HLG in coded order. The decoder supplies presentation ticks in the
/// source media clock. Reject a shifted, missing or duplicated observation.
pub fn prepare_portable_live_styles(
    movie: &[u8],
    pts: &[u64],
    width: u16,
    height: u16,
    rgb48: &[u8],
) -> Result<PortableLiveStyleGuides> {
    let timing = live_hlg_timeline(movie).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    if ![width, height]
        .iter()
        .all(|d| (2..=128).contains(d) && d.is_multiple_of(2))
        || pts != &timing.boundaries[..timing.boundaries.len() - 1]
    {
        return Err(RuntimeError::new(
            CONTEXT,
            "mismatched observation geometry or presentation ticks",
        ));
    }
    let stride = usize::from(width) * usize::from(height) * 6;
    if rgb48.len() != stride * pts.len() {
        return Err(RuntimeError::new(CONTEXT, "unexpected RGB48 byte count"));
    }
    let decode = |word: &[u8; 2]| {
        // Reference white for this scene proxy is HLG signal 0.5.
        let code = f64::from(u16::from_le_bytes(*word)) / 65535.;
        decode_hlg(code)
            .map(|v| (12. * v) as f32)
            .map_err(|e| RuntimeError::external(CONTEXT, e))
    };
    let peak = rgb48
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .max_by_key(|p| u16::from_le_bytes(*p))
        .ok_or_else(|| RuntimeError::new(CONTEXT, "empty clip"))?;
    let exposure = decode(&peak)?.max(1.);
    let mut frames = Vec::with_capacity(pts.len());
    for frame in rgb48.chunks_exact(stride) {
        let linear = frame
            .as_chunks::<2>()
            .0
            .iter()
            .map(decode)
            .collect::<Result<Vec<_>>>()?;
        frames.push(
            apple_live_frame_style(&linear, exposure)
                .map_err(|e| RuntimeError::external(CONTEXT, e))?,
        );
    }
    let neutral_texture =
        apple_live_texture_metadata().map_err(|e| RuntimeError::external(CONTEXT, e))?;
    Ok(PortableLiveStyleGuides {
        timing,
        frames,
        neutral_texture,
    })
}

fn scaled_even_dimensions(width: u16, height: u16, max_edge: u32) -> (u32, u32) {
    let w = f64::from(width.max(2));
    let h = f64::from(height.max(2));
    let scale = (f64::from(max_edge) / w.max(h)).min(1.0);
    let tw = (((w * scale) / 2.0).round() as u32).max(1) * 2;
    let th = (((h * scale) / 2.0).round() as u32).max(1) * 2;
    (tw.max(2), th.max(2))
}

fn run_ffmpeg_decode(
    input_mov: &Path,
    width: u32,
    height: u32,
    pix_fmt: &str,
    output_raw: &Path,
) -> Result<Vec<u8>> {
    let scale_filter = format!("scale={width}:{height}:flags=area");
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-noautorotate",
            "-i",
        ])
        .arg(input_mov)
        .args([
            "-vsync",
            "0",
            "-vf",
            &scale_filter,
            "-pix_fmt",
            pix_fmt,
            "-f",
            "rawvideo",
        ])
        .arg(output_raw)
        .output()
        .map_err(|error| {
            RuntimeError::new(
                CONTEXT,
                format!(
                    "portable Live Photo Styles requires `ffmpeg` on PATH for video decoding: {error}"
                ),
            )
        })?;
    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        return Err(RuntimeError::new(
            CONTEXT,
            format!("ffmpeg video decode failed: {}", stderr.trim()),
        ));
    }
    fs::read(output_raw).map_err(|error| RuntimeError::external(CONTEXT, error))
}

fn decode_rgb48_frames_to_linear_rec2020(
    raw: &[u8],
    frame_count: usize,
    width: usize,
    height: usize,
    is_hlg: bool,
) -> Result<Vec<Vec<f32>>> {
    let frame_bytes = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(6))
        .ok_or_else(|| RuntimeError::new(CONTEXT, "decoded frame byte count overflows"))?;
    let expected = frame_bytes
        .checked_mul(frame_count)
        .ok_or_else(|| RuntimeError::new(CONTEXT, "decoded sequence byte count overflows"))?;
    if raw.len() != expected {
        return Err(RuntimeError::new(
            CONTEXT,
            format!(
                "ffmpeg decoded {} bytes; expected {expected} ({frame_count} frames at {width}x{height} rgb48le)",
                raw.len()
            ),
        ));
    }
    let mut frames = Vec::with_capacity(frame_count);
    for chunk in raw.chunks_exact(frame_bytes) {
        let mut linear = Vec::with_capacity(width * height * 3);
        for pixel in chunk.as_chunks::<6>().0 {
            let r_code = f64::from(u16::from_le_bytes([pixel[0], pixel[1]])) / 65_535.0;
            let g_code = f64::from(u16::from_le_bytes([pixel[2], pixel[3]])) / 65_535.0;
            let b_code = f64::from(u16::from_le_bytes([pixel[4], pixel[5]])) / 65_535.0;
            if is_hlg {
                let r = (12.0
                    * decode_hlg(r_code).map_err(|e| RuntimeError::external(CONTEXT, e))?)
                    as f32;
                let g = (12.0
                    * decode_hlg(g_code).map_err(|e| RuntimeError::external(CONTEXT, e))?)
                    as f32;
                let b = (12.0
                    * decode_hlg(b_code).map_err(|e| RuntimeError::external(CONTEXT, e))?)
                    as f32;
                linear.extend_from_slice(&[r, g, b]);
            } else {
                let sdr = [
                    decode_srgb(r_code),
                    decode_srgb(g_code),
                    decode_srgb(b_code),
                ];
                let bt = sdr_linear_to_bt2020(sdr, SdrColorSpace::Srgb);
                linear.extend_from_slice(&[bt[0] as f32, bt[1] as f32, bt[2] as f32]);
            }
        }
        frames.push(linear);
    }
    Ok(frames)
}

fn encode_u16_frames_in_process_main10(
    runtime: &PortableRuntime,
    width: u32,
    height: u32,
    frames: &[Vec<u16>],
    quality: u8,
) -> Result<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut hvcc = Vec::new();
    let mut samples = Vec::with_capacity(frames.len());
    let mut scratch = Vec::with_capacity((width * height * 6) as usize);
    for frame in frames {
        scratch.clear();
        for &code in frame {
            scratch.extend_from_slice(&code.to_le_bytes());
        }
        let encoded = runtime
            .heif
            .encode_main10_video_log_frame(width, height, &scratch, quality)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        if hvcc.is_empty() {
            hvcc = encoded.hvcc;
        }
        samples.push(encoded.payload);
    }
    if hvcc.is_empty() || samples.len() != frames.len() {
        return Err(RuntimeError::new(
            CONTEXT,
            "in-process Main10 video encoding produced incomplete output",
        ));
    }
    Ok((hvcc, samples))
}

fn encode_l8_frames_in_process(
    runtime: &PortableRuntime,
    width: u32,
    height: u32,
    frames: &[Vec<u8>],
) -> Result<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut hvcc = Vec::new();
    let mut samples = Vec::with_capacity(frames.len());
    for frame in frames {
        let encoded = runtime
            .heif
            .encode_hevc_l8_matte_frame(width, height, frame, PORTABLE_LIVE_MATTE_QUALITY)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        if hvcc.is_empty() {
            hvcc = encoded.hvcc;
        }
        samples.push(encoded.payload);
    }
    if hvcc.is_empty() || samples.len() != frames.len() {
        return Err(RuntimeError::new(
            CONTEXT,
            "in-process L8 semantic matte encoding produced incomplete output",
        ));
    }
    Ok((hvcc, samples))
}

/// Re-encode a Mode B styled primary video donor MOV via `ffmpeg` (explicit
/// opt-in Mode B only) using Rust's deterministic `apple_live_apply_portable_style`.
fn reencode_portable_mode_b_primary(
    source_mov_path: &Path,
    timing: &LivePrimaryVideoTimeline,
    params: AppleLiveStyleApplyParams,
    staging: &Path,
) -> Result<Vec<u8>> {
    let frame_count = timing.boundaries.len().saturating_sub(1);
    let w = u32::from(timing.width);
    let h = u32::from(timing.height);
    let duration_sec = (timing.boundaries.last().copied().unwrap_or(1) as f64)
        / f64::from(timing.timescale.max(1));
    let fps = (frame_count as f64 / duration_sec.max(0.05)).clamp(1.0, 120.0);
    let donor_path = staging.join("mode-b-donor.mov");
    let size_arg = format!("{w}x{h}");
    let fps_arg = format!("{fps:.6}");
    let timescale_arg = timing.timescale.to_string();
    // A single 89-frame OPPO clip exceeds 6 GiB even as packed RGB48.
    // Pass one display-order frame at a time between the two codecs.
    let io_error = |error| RuntimeError::external(CONTEXT, error);
    let mut encoder = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb48le",
            "-s:v",
            &size_arg,
            "-r",
            &fps_arg,
            "-i",
        ])
        .arg("pipe:0")
        .args([
            "-vf",
            "scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc",
            "-c:v",
            "libx265",
            "-bf",
            "0",
            "-tag:v",
            "hvc1",
            "-pix_fmt",
            "yuv420p10le",
            "-crf",
            "18",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "arib-std-b67",
            "-colorspace",
            "bt2020nc",
            "-movflags",
            "+write_colr",
            "-video_track_timescale",
            &timescale_arg,
            "-frames:v",
            &frame_count.to_string(),
        ])
        .arg(&donor_path)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(io_error)?;
    let mut decoder = match Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-noautorotate",
            "-i",
        ])
        .arg(source_mov_path)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb48le",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let _ = encoder.kill();
            let _ = encoder.wait();
            return Err(io_error(error));
        }
    };
    let transfer = (|| {
        let mut input = decoder.stdout.take().expect("piped decoder");
        let mut output = encoder.stdin.take().expect("piped encoder");
        let mut raw = vec![0; w as usize * h as usize * 6];
        for _ in 0..frame_count {
            input.read_exact(&mut raw).map_err(io_error)?;
            let frames = decode_rgb48_frames_to_linear_rec2020(
                &raw,
                1,
                w as usize,
                h as usize,
                timing.is_hlg,
            )?;
            let styled =
                apple_live_apply_portable_style(&frames[0], w as usize, h as usize, params)
                    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
            for (word, v) in raw.as_chunks_mut::<2>().0.iter_mut().zip(styled) {
                let encoded = encode_hlg((f64::from(v) / 12.0).clamp(0.0, 1.0))
                    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
                word.copy_from_slice(&((encoded * 65_535.0).round() as u16).to_le_bytes());
            }
            output.write_all(&raw).map_err(io_error)?;
        }
        drop(output);
        if input.read(&mut [0]).map_err(io_error)? != 0 {
            return Err(RuntimeError::new(CONTEXT, "unexpected extra primary frame"));
        }
        Ok(())
    })();
    if transfer.is_err() {
        let _ = decoder.kill();
        let _ = encoder.kill();
    }
    let decoded = decoder.wait();
    let encoded = encoder.wait();
    transfer?;
    if !decoded.map_err(io_error)?.success() || !encoded.map_err(io_error)?.success() {
        return Err(RuntimeError::new(
            CONTEXT,
            "ffmpeg Mode B primary video conversion failed",
        ));
    }
    fs::read(&donor_path).map_err(|error| RuntimeError::external(CONTEXT, error))
}

/// Core portable Live Photo MOV assembly from already-observed linear frames,
/// raw semantic mattes, and per-frame face attitudes. Encodes all auxiliary
/// tracks strictly in-process via `libheif` + `x265` (zero `ffmpeg`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_portable_live_movie_from_observations(
    runtime: &PortableRuntime,
    still: &[u8],
    movie: &[u8],
    timing: &LivePrimaryVideoTimeline,
    video_frames: &[Vec<f32>],
    video_size: (u32, u32),
    raw_mattes: &LiveRawMattes,
    per_frame_faces: &[Vec<AppleLiveFaceAttitude>],
    apply_style: Option<AppleLiveStyleApplyParams>,
    mode_b_donor_movie: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let (thumb_w, thumb_h) = video_size;
    let still_anchor = reconstruct_still_hdr_anchor(
        still,
        movie,
        timing.timescale,
        &timing.boundaries,
        (thumb_w as usize, thumb_h as usize),
        video_frames,
    );
    let computed = compute_live_style_clip(
        video_frames,
        (thumb_w as usize, thumb_h as usize),
        raw_mattes,
        per_frame_faces,
        still_anchor.as_ref(),
        apply_style,
        None,
    )?;

    let (thumb_hvcc, thumbnails) = encode_u16_frames_in_process_main10(
        runtime,
        thumb_w,
        thumb_h,
        &computed.thumbnail_rgb16,
        PORTABLE_LIVE_LOG_QUALITY,
    )?;

    let matte_w = raw_mattes.width as u32;
    let matte_h = raw_mattes.height as u32;
    let (person_hvcc, person_samples) =
        encode_l8_frames_in_process(runtime, matte_w, matte_h, &computed.stabilized_person)?;
    let (skin_hvcc, skin_samples) =
        encode_l8_frames_in_process(runtime, matte_w, matte_h, &computed.stabilized_skin)?;
    let (sky_hvcc, sky_samples) =
        encode_l8_frames_in_process(runtime, matte_w, matte_h, &computed.stabilized_sky)?;

    let person_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &person_hvcc, None, None)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let skin_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &skin_hvcc, None, None)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let sky_entry =
        auxiliary_hvc1_sample_entry(matte_w as u16, matte_h as u16, &sky_hvcc, None, None)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let mut delta_holder: Option<(Vec<u8>, Vec<Vec<u8>>)> = None;
    let mut base_movie = movie.to_vec();
    if let Some(delta_frames) = computed.delta_rgb16.as_ref() {
        let (delta_hvcc, delta_samples) = encode_u16_frames_in_process_main10(
            runtime,
            thumb_w,
            thumb_h,
            delta_frames,
            PORTABLE_LIVE_DELTA_QUALITY,
        )?;
        let delta_entry = auxiliary_hvc1_sample_entry(
            thumb_w as u16,
            thumb_h as u16,
            &delta_hvcc,
            Some((9, 1, 9)),
            None,
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        delta_holder = Some((delta_entry, delta_samples));
        let donor = mode_b_donor_movie
            .ok_or_else(|| RuntimeError::new(CONTEXT, "Mode B requires a styled primary"))?;
        base_movie = replace_live_styled_primary(movie, donor)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    }

    let mut extra_tracks = vec![
        AppleLiveStyleAuxTrack {
            tag: PERSON_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &timing.boundaries,
            sample_entry: &person_entry,
            samples: &person_samples,
        },
        AppleLiveStyleAuxTrack {
            tag: SKIN_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &timing.boundaries,
            sample_entry: &skin_entry,
            samples: &skin_samples,
        },
        AppleLiveStyleAuxTrack {
            tag: SKY_MATTE_VIDEO_TAG,
            width: matte_w as u16,
            height: matte_h as u16,
            boundaries: &timing.boundaries,
            sample_entry: &sky_entry,
            samples: &sky_samples,
        },
    ];
    if let Some((ref delta_entry, ref delta_samples)) = delta_holder {
        extra_tracks.push(AppleLiveStyleAuxTrack {
            tag: SMART_STYLE_DELTA_MAP_TAG,
            width: thumb_w as u16,
            height: thumb_h as u16,
            boundaries: &timing.boundaries,
            sample_entry: delta_entry,
            samples: delta_samples,
        });
    }

    let fallback_texture = computed
        .texture_properties
        .first()
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    add_apple_live_style_tracks_with_options(
        &base_movie,
        &AppleLiveStyleMovieOptions {
            frames: AppleLiveStyleFrames {
                track_id: timing.track_id,
                timescale: timing.timescale,
                boundaries: &timing.boundaries,
                width: thumb_w as u16,
                height: thumb_h as u16,
                hvcc: &thumb_hvcc,
                thumbnail_samples: &thumbnails,
                style_properties: &computed.style_properties,
                texture_properties: fallback_texture,
                aac: &timing.aac,
            },
            per_frame_texture_properties: &computed.texture_properties,
            extra_auxiliary_tracks: &extra_tracks,
            controls: computed.controls,
        },
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))
}

/// Full cross-platform Portable Live Photo Styles pair enricher (P1–P5).
pub(crate) fn build_pair(
    runtime: &PortableRuntime,
    options: &PortableStylesOptions,
    still: &[u8],
    movie: &[u8],
    apply_style: Option<AppleLiveStyleApplyParams>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let timing =
        live_primary_video_timeline(movie).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    let frame_count = timing.boundaries.len().saturating_sub(1);
    if frame_count == 0 {
        return Err(RuntimeError::new(
            CONTEXT,
            "Live Photo companion video contains no frames",
        ));
    }

    let staging = tempfile::Builder::new()
        .prefix("xdremux-portable-live-styles-")
        .tempdir()
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let source_mov_path = staging.path().join("source.mov");
    fs::write(&source_mov_path, movie).map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let (thumb_w, thumb_h) = scaled_even_dimensions(timing.width, timing.height, 128);
    let (matte_w, matte_h) = scaled_even_dimensions(timing.width, timing.height, 256);

    // 1. Decode video frames via external `ffmpeg` (decode only; fail-closed).
    let thumb_raw = run_ffmpeg_decode(
        &source_mov_path,
        thumb_w,
        thumb_h,
        "rgb48le",
        &staging.path().join("thumb.rgb48"),
    )?;
    let video_frames = decode_rgb48_frames_to_linear_rec2020(
        &thumb_raw,
        frame_count,
        thumb_w as usize,
        thumb_h as usize,
        timing.is_hlg,
    )?;

    let matte_rgb24 = run_ffmpeg_decode(
        &source_mov_path,
        matte_w,
        matte_h,
        "rgb24",
        &staging.path().join("matte.rgb24"),
    )?;
    let rgb24_frame_bytes = (matte_w as usize) * (matte_h as usize) * 3;
    if matte_rgb24.len() != rgb24_frame_bytes * frame_count {
        return Err(RuntimeError::new(
            CONTEXT,
            "ffmpeg RGB24 decode count does not match video timeline",
        ));
    }

    // 2. Run persistent `xdremux-infer` per frame for Person/Skin/Sky masks & faces.
    let client = PortableInferClient::new(options.infer.clone());
    let mut raw_person = Vec::with_capacity(frame_count);
    let mut raw_skin = Vec::with_capacity(frame_count);
    let mut raw_sky = Vec::with_capacity(frame_count);
    let mut per_frame_faces = Vec::with_capacity(frame_count);
    let infer_dir = staging.path().join("infer");
    fs::create_dir_all(&infer_dir).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let frame_rgb_path = infer_dir.join("frame.rgb");

    for frame_rgb in matte_rgb24.chunks_exact(rgb24_frame_bytes) {
        fs::write(&frame_rgb_path, frame_rgb)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let obs = client.infer_styles_and_texture(&frame_rgb_path, matte_w, matte_h, &infer_dir)?;
        let extract_mask = |key: &str| -> Result<Vec<u8>> {
            let mask = obs.masks.get(key).ok_or_else(|| {
                RuntimeError::new(
                    CONTEXT,
                    format!("xdremux-infer omitted required '{key}' video mask"),
                )
            })?;
            Ok(resize_semantic_matte(mask, matte_w, matte_h)?.pixels)
        };
        raw_person.push(extract_mask("person")?);
        raw_skin.push(extract_mask("skin")?);
        raw_sky.push(extract_mask("sky")?);
        per_frame_faces.push(live_face_attitudes(&obs.faces));
    }

    let raw_mattes = LiveRawMattes {
        width: matte_w as usize,
        height: matte_h as usize,
        person: raw_person,
        skin: raw_skin,
        sky: raw_sky,
    };

    // 3. Optional Mode B primary video re-encoding.
    let mode_b_donor = if let Some(params) = apply_style {
        Some(reencode_portable_mode_b_primary(
            &source_mov_path,
            &timing,
            params,
            staging.path(),
        )?)
    } else {
        None
    };

    // 4. Assemble MOV via shared Rust P1–P5 core + in-process libheif/x265 encoders.
    let styled_movie = assemble_portable_live_movie_from_observations(
        runtime,
        still,
        movie,
        &timing,
        &video_frames,
        (thumb_w, thumb_h),
        &raw_mattes,
        &per_frame_faces,
        apply_style,
        mode_b_donor.as_deref(),
    )?;

    // 5. Enrich still cover via existing Portable Styles + Texture pipeline.
    let still_dir = staging.path().join("still");
    fs::create_dir_all(&still_dir).map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let styled_still = build_live_still_bytes(runtime, still, &still_dir, options)?;

    Ok((styled_still, styled_movie))
}

/// Map detector faces to Texture face attitude metadata without replacing
/// any observed value.
fn live_face_attitudes(faces: &[TextureFaceObservation]) -> Vec<AppleLiveFaceAttitude> {
    faces
        .iter()
        .map(|f| AppleLiveFaceAttitude {
            bbox_xywh: [
                f.face_roi.x,
                f.face_roi.y,
                f.face_roi.width,
                f.face_roi.height,
            ],
            confidence: f.confidence,
            pitch_deg: f.pose.pitch,
            yaw_deg: f.pose.yaw,
            roll_deg: f.pose.roll,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use xdremux_engine::{
        parse_binary_plist, AppleLiveStyleCast, AppleTextureValue, APPLE_LIVE_KEY1_BYTE_COUNT,
    };
    use xdremux_format::isobmff::make_box;
    use xdremux_format::FourCC;
    use xdremux_motion_photo::{
        extract_apple_live_style_movie, SMART_STYLE_INFO_KEY, SMART_STYLE_LINEAR_THUMBNAIL_TAG,
        TEXTURE_STYLE_INFO_KEY,
    };

    fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        make_box(FourCC::new(*kind), &parts.concat()).unwrap()
    }

    #[test]
    fn portable_face_attitudes_keep_detector_confidence() {
        let face = TextureFaceObservation {
            face_roi: xdremux_engine::TextureNormalizedRect {
                x: 0.2,
                y: 0.3,
                width: 0.25,
                height: 0.3,
            },
            confidence: 0.37,
            pose: xdremux_engine::TextureFacePoseDegrees {
                pitch: 2.0,
                yaw: -4.0,
                roll: 1.0,
            },
            landmarks_76: [xdremux_engine::TextureNormalizedPoint::new(0.3, 0.4); 76],
        };
        let attitudes = live_face_attitudes(&[face]);
        assert_eq!(attitudes.len(), 1);
        assert_eq!(attitudes[0].confidence, 0.37);
        assert_eq!(attitudes[0].bbox_xywh, [0.2, 0.3, 0.25, 0.3]);
        assert_eq!(
            (
                attitudes[0].pitch_deg,
                attitudes[0].yaw_deg,
                attitudes[0].roll_deg
            ),
            (2.0, -4.0, 1.0)
        );
    }

    fn tbl(kind: &[u8; 4], words: &[u32]) -> Vec<u8> {
        bx(
            kind,
            &[&words
                .iter()
                .flat_map(|w| w.to_be_bytes())
                .collect::<Vec<_>>()],
        )
    }

    fn minimal_live_mov(frame_count: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", &[b"qt  \0\0\0\0qt  "]);
        let data_start = (ftyp.len() + 8) as u32;
        let payload = vec![0xAA_u8; (frame_count * 4) as usize];
        let mdat = bx(b"mdat", &[&payload]);
        let dur = frame_count * 20;
        let header_times = [600u32.to_be_bytes(), dur.to_be_bytes()].concat();
        let mdhd = bx(b"mdhd", &[&[0; 12], &header_times, &[0; 4]]);
        let hdlr = bx(b"hdlr", &[&[0; 8], b"vide"]);
        let mut tkhd = [0u8; 84];
        tkhd[3] = 3;
        tkhd[15] = 1;
        let tkhd = bx(b"tkhd", &[&tkhd]);
        let mut entry = [0u8; 78];
        entry[7] = 1;
        entry[24..26].copy_from_slice(&64u16.to_be_bytes());
        entry[26..28].copy_from_slice(&48u16.to_be_bytes());
        let mut hvcc = [0u8; 23];
        hvcc[0] = 1;
        hvcc[1] = 2;
        hvcc[16] = 1;
        hvcc[17] = 2;
        hvcc[18] = 2;
        let hvcc = bx(b"hvcC", &[&hvcc]);
        let colr = bx(b"colr", &[b"nclc", &[0, 9, 0, 18, 0, 9]]);
        let entry = bx(b"hvc1", &[&entry, &hvcc, &colr]);
        let stsd = bx(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], &entry]);
        let stts = tbl(b"stts", &[0, 1, frame_count, 20]);
        let stsz = tbl(b"stsz", &[0, 4, frame_count]);
        let stsc = tbl(b"stsc", &[0, 1, 1, frame_count, 1]);
        let stco = tbl(b"stco", &[0, 1, data_start]);
        let stbl = bx(b"stbl", &[&stsd, &stts, &stsz, &stsc, &stco]);
        let minf = bx(b"minf", &[&stbl]);
        let mdia = bx(b"mdia", &[&mdhd, &hdlr, &minf]);
        let trak = bx(b"trak", &[&tkhd, &mdia]);
        let mvhd = bx(b"mvhd", &[&[0; 12], &header_times]);
        let meta_hdlr = bx(b"hdlr", &[&[0; 8], b"mdta", &[0; 13]]);
        let meta_keys = tbl(b"keys", &[0, 0]);
        let meta_ilst = bx(b"ilst", &[]);
        let meta = bx(b"meta", &[&meta_hdlr, &meta_keys, &meta_ilst]);
        let moov = bx(b"moov", &[&mvhd, &trak, &meta]);
        [ftyp, mdat, moov].concat()
    }

    #[test]
    fn portable_in_process_assembles_mode_a_and_mode_b_with_all_aux_tracks() {
        let runtime = PortableRuntime::new();
        let n = 3usize;
        let (w, h) = (32u32, 24u32);
        let movie = minimal_live_mov(n as u32);
        let timing = live_primary_video_timeline(&movie).unwrap();
        assert_eq!(timing.boundaries.len(), n + 1);
        assert!(timing.is_hlg);

        let frames: Vec<Vec<f32>> = (0..n)
            .map(|t| {
                let mut rgb = Vec::with_capacity((w * h * 3) as usize);
                for y in 0..h {
                    for x in 0..w {
                        let v = 0.2 + 0.3 * (x as f32 / w as f32) + 0.05 * t as f32;
                        rgb.extend_from_slice(&[
                            v,
                            v * 0.9,
                            v * 0.8 + 0.05 * (y as f32 / h as f32),
                        ]);
                    }
                }
                rgb
            })
            .collect();
        let raw_mattes = LiveRawMattes {
            width: w as usize,
            height: h as usize,
            person: vec![vec![0u8; (w * h) as usize]; n],
            skin: vec![vec![0u8; (w * h) as usize]; n],
            sky: vec![vec![200u8; (w * h) as usize]; n],
        };
        let faces = vec![
            vec![AppleLiveFaceAttitude {
                bbox_xywh: [0.25, 0.2, 0.3, 0.35],
                confidence: 0.92,
                pitch_deg: 1.5,
                yaw_deg: -3.0,
                roll_deg: 0.5,
            }];
            n
        ];

        // Mode A: bypassed = 1, 4 aux tracks (linear thumb + person + skin + sky)
        let mode_a_mov = assemble_portable_live_movie_from_observations(
            &runtime,
            &[],
            &movie,
            &timing,
            &frames,
            (w, h),
            &raw_mattes,
            &faces,
            None,
            None,
        )
        .expect("Mode A portable Live Photo MOV assembly should succeed");
        let extracted_a = extract_apple_live_style_movie(&mode_a_mov).unwrap();
        let tags_a: Vec<&str> = extracted_a
            .aux_tracks
            .iter()
            .map(|t| t.tag.as_str())
            .collect();
        assert!(tags_a.contains(&SMART_STYLE_LINEAR_THUMBNAIL_TAG));
        assert!(tags_a.contains(&PERSON_MATTE_VIDEO_TAG));
        assert!(tags_a.contains(&SKIN_MATTE_VIDEO_TAG));
        assert!(tags_a.contains(&SKY_MATTE_VIDEO_TAG));
        assert!(!tags_a.contains(&SMART_STYLE_DELTA_MAP_TAG));
        assert!(extracted_a
            .metadata_tracks
            .iter()
            .any(|t| t.key == SMART_STYLE_INFO_KEY && t.plists.len() == n));
        assert!(extracted_a
            .metadata_tracks
            .iter()
            .any(|t| t.key == TEXTURE_STYLE_INFO_KEY && t.plists.len() == n));

        // Mode B: bypassed = 0, 5 aux tracks (+ StyleDeltaMap), 1,152-byte Key 1
        let params = AppleLiveStyleApplyParams {
            cast: AppleLiveStyleCast::Gold,
            tone: -0.2,
            color: 0.25,
            intensity: 0.85,
        };
        let mode_b_mov = assemble_portable_live_movie_from_observations(
            &runtime,
            &[],
            &movie,
            &timing,
            &frames,
            (w, h),
            &raw_mattes,
            &faces,
            Some(params),
            Some(&movie),
        )
        .expect("Mode B portable Live Photo MOV assembly should succeed");
        let extracted_b = extract_apple_live_style_movie(&mode_b_mov).unwrap();
        let tags_b: Vec<&str> = extracted_b
            .aux_tracks
            .iter()
            .map(|t| t.tag.as_str())
            .collect();
        assert!(tags_b.contains(&SMART_STYLE_DELTA_MAP_TAG));
        let style_track = extracted_b
            .metadata_tracks
            .iter()
            .find(|t| t.key == SMART_STYLE_INFO_KEY)
            .unwrap();
        let plist = parse_binary_plist(&style_track.plists[0]).unwrap();
        let AppleTextureValue::Dictionary(dict) = plist else {
            panic!("expected dictionary");
        };
        let AppleTextureValue::Data(key1) = dict.get("1").expect("Mode B must write key 1") else {
            panic!("expected binary data for key 1");
        };
        assert_eq!(key1.len(), APPLE_LIVE_KEY1_BYTE_COUNT);
    }
}
