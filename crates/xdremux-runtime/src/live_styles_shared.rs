//! Shared Rust P1–P5 Live Photo Styles processing core.
//!
//! Both the macOS Apple Adapter path (`apple_live_styles.rs`) and the
//! cross-platform Portable path (`portable_live.rs`) delegate to this module so
//! matte stabilization (P1), joint still+video scene reconstruction (P2),
//! decoupled exposure/base-gain/constrained-GTC calibration (P3), dynamic
//! per-frame Texture face attitude metadata (P4), and Mode B non-bypass
//! reverse Key 1 + StyleDeltaMap learning (P5) share one deterministic Rust
//! implementation.

use xdremux_codec::{orient_heif_rgb_f32, LibHeifProvider};
use xdremux_engine::{
    apple_live_apply_portable_style, apple_live_clip_styles,
    apple_live_learn_reverse_key1_and_delta, apple_live_non_bypass_frame_style,
    apple_live_texture_metadata_for_frame, estimate_live_clip_exposure_and_gain,
    AppleLiveFaceAttitude, AppleLiveStyleApplyParams,
};
use xdremux_hdr::{
    area_resize_linear_rgb, decode_srgb, linear_rec2020_luminance, reconstruct_bt2020_hdr,
    reconstruct_live_scene_sequence, sdr_linear_to_bt2020, stabilize_live_matte_sequence,
    GainMapSamples, LiveFrameSemanticGuides, LiveStillSceneAnchor, LiveVideoMotionChain,
    SceneLinearRgb,
};
use xdremux_motion_photo::{read_live_photo_still_time, AppleLiveStyleControls};

use crate::{Result, RuntimeError};

const CONTEXT: &str = "Live Photo Styles core";

/// Owned still-cover HDR/SDR luminance anchor aligned to the video timeline.
#[derive(Debug, Clone)]
pub(crate) struct OwnedStillSceneAnchor {
    pub sdr_luma: Vec<[f32; 1]>,
    pub hdr_luma: Vec<[f32; 1]>,
    pub still_size: (usize, usize),
    pub still_frame_index: usize,
}

impl OwnedStillSceneAnchor {
    pub(crate) fn as_ref(&self) -> LiveStillSceneAnchor<'_> {
        LiveStillSceneAnchor {
            sdr_luma: &self.sdr_luma,
            hdr_luma: &self.hdr_luma,
            still_size: self.still_size,
            still_frame_index: self.still_frame_index,
        }
    }
}

/// Raw per-frame semantic mattes observed by Vision (macOS) or `xdremux-infer` (Portable).
#[derive(Debug, Clone)]
pub(crate) struct LiveRawMattes {
    pub width: usize,
    pub height: usize,
    pub person: Vec<Vec<u8>>,
    pub skin: Vec<Vec<u8>>,
    pub sky: Vec<Vec<u8>>,
}

/// Complete deterministic P1–P5 outputs ready for platform HEVC encoding & MOV muxing.
#[derive(Debug, Clone)]
pub(crate) struct LiveStyleComputedClip {
    pub stabilized_person: Vec<Vec<u8>>,
    pub stabilized_skin: Vec<Vec<u8>>,
    pub stabilized_sky: Vec<Vec<u8>>,
    pub thumbnail_rgb16: Vec<Vec<u16>>,
    pub style_properties: Vec<Vec<u8>>,
    pub texture_properties: Vec<Vec<u8>>,
    /// Mode B (`bypassed = 0`) residual `StyleDeltaMap` RGB16 codes (`video_w * video_h * 3` per frame).
    pub delta_rgb16: Option<Vec<Vec<u16>>>,
    pub controls: AppleLiveStyleControls,
    #[allow(dead_code)]
    pub still_anchor_used: bool,
    #[allow(dead_code)]
    pub still_registration_correlation: Option<f64>,
    #[allow(dead_code)]
    pub mode_b_max_replay_rmse: Option<f64>,
}

/// Find the video frame index closest to `still_time_seconds` in `boundaries[..n]`.
pub(crate) fn find_still_frame_index(
    timescale: u32,
    boundaries: &[u64],
    still_time_seconds: Option<f64>,
) -> usize {
    let frame_count = boundaries.len().saturating_sub(1);
    if frame_count <= 1 {
        return 0;
    }
    let Some(target) = still_time_seconds.filter(|t| t.is_finite() && *t >= 0.0) else {
        return frame_count / 2;
    };
    if timescale == 0 {
        return frame_count / 2;
    }
    let scale = f64::from(timescale);
    boundaries[..frame_count]
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let da = ((**a as f64) / scale - target).abs();
            let db = ((**b as f64) / scale - target).abs();
            da.total_cmp(&db)
        })
        .map_or(frame_count / 2, |(index, _)| index)
}

fn rotate_luma_90_cw(src: &[[f32; 1]], w: usize, h: usize) -> (Vec<[f32; 1]>, (usize, usize)) {
    let mut dst = vec![[0.0_f32]; w * h];
    for y in 0..h {
        for x in 0..w {
            let nx = h - 1 - y;
            let ny = x;
            dst[ny * h + nx] = src[y * w + x];
        }
    }
    (dst, (h, w))
}

fn rotate_luma_270_cw(src: &[[f32; 1]], w: usize, h: usize) -> (Vec<[f32; 1]>, (usize, usize)) {
    let mut dst = vec![[0.0_f32]; w * h];
    for y in 0..h {
        for x in 0..w {
            let nx = y;
            let ny = w - 1 - x;
            dst[ny * h + nx] = src[y * w + x];
        }
    }
    (dst, (h, w))
}

fn luma_ncc_resized(
    a: &[[f32; 1]],
    a_size: (usize, usize),
    b: &[[f32; 1]],
    b_size: (usize, usize),
) -> f64 {
    let (aw, ah) = a_size;
    let (bw, bh) = b_size;
    if aw == 0 || ah == 0 || bw == 0 || bh == 0 {
        return -1.0;
    }
    let mut sum_a = 0.0_f64;
    let mut sum_b = 0.0_f64;
    let n = (bw * bh) as f64;
    let mut sa = Vec::with_capacity(bw * bh);
    for y in 0..bh {
        let ay = ((y * ah) / bh).min(ah - 1);
        for x in 0..bw {
            let ax = ((x * aw) / bw).min(aw - 1);
            let va = (f64::from(a[ay * aw + ax][0]).max(1e-5)).ln();
            let vb = (f64::from(b[y * bw + x][0]).max(1e-5)).ln();
            sa.push((va, vb));
            sum_a += va;
            sum_b += vb;
        }
    }
    let ma = sum_a / n;
    let mb = sum_b / n;
    let (mut num, mut da, mut db) = (0.0_f64, 0.0_f64, 0.0_f64);
    for (va, vb) in sa {
        let xa = va - ma;
        let xb = vb - mb;
        num += xa * xb;
        da += xa * xa;
        db += xb * xb;
    }
    let denom = (da * db).sqrt();
    if denom <= 1e-12 {
        -1.0
    } else {
        num / denom
    }
}

/// Reconstruct an optional still-cover SDR/HDR Rec.2020 luminance anchor from
/// an ISO Gain Map HEIF still. Returns `None` cleanly when the still lacks a
/// valid base-space Gain Map (triggering explicit single-video fallback in P2).
pub(crate) fn reconstruct_still_hdr_anchor(
    still_heif: &[u8],
    movie: &[u8],
    timescale: u32,
    boundaries: &[u64],
    video_size: (usize, usize),
    video_frames: &[Vec<f32>],
) -> Option<OwnedStillSceneAnchor> {
    let semantics = xdremux_heif::validate_gain_map_semantics(still_heif).ok()?;
    if !semantics.metadata.use_base_color_space {
        return None;
    }
    let base_space = xdremux_heif::primary_sdr_color_space(still_heif).ok()?;
    let geometry = xdremux_heif::primary_coded_geometry(still_heif).ok()?;
    let provider = LibHeifProvider::new();
    let structure = semantics.structure;
    let mut base = provider
        .decode_coded_item_normalized(still_heif, structure.primary_item_id, 3)
        .ok()?;
    let gain = provider
        .decode_coded_item_normalized(
            still_heif,
            structure.gain_map_item_id,
            structure.channel_count,
        )
        .ok()?;
    if (base.width, base.height) != (geometry.width, geometry.height)
        || (gain.width, gain.height) != (structure.width, structure.height)
    {
        return None;
    }
    base.samples
        .iter_mut()
        .for_each(|v| *v = decode_srgb(f64::from(*v)) as f32);
    let base_scene = SceneLinearRgb {
        width: base.width as usize,
        height: base.height as usize,
        samples: base.samples,
    };
    let hdr_bt2020 = reconstruct_bt2020_hdr(
        &base_scene,
        GainMapSamples {
            width: gain.width as usize,
            height: gain.height as usize,
            channels: usize::from(gain.channels),
            data: &gain.samples,
        },
        &semantics.metadata,
        base_space,
    )
    .ok()?;

    let max_edge = (video_size.0.max(video_size.1) as u32).max(64);
    let mut sdr_small = area_resize_linear_rgb(&base_scene, max_edge).ok()?;
    for px in sdr_small.samples.as_chunks_mut::<3>().0 {
        let bt = sdr_linear_to_bt2020(px.map(f64::from), base_space);
        *px = bt.map(|v| v as f32);
    }
    let hdr_small = area_resize_linear_rgb(&hdr_bt2020, max_edge).ok()?;

    let (sw, sh, sdr_oriented) = orient_heif_rgb_f32(
        &sdr_small.samples,
        sdr_small.width as u32,
        sdr_small.height as u32,
        geometry.quarter_turns_ccw,
        geometry.mirror_axis,
        geometry.mirror_before_rotation,
    )
    .ok()?;
    let (hw, hh, hdr_oriented) = orient_heif_rgb_f32(
        &hdr_small.samples,
        hdr_small.width as u32,
        hdr_small.height as u32,
        geometry.quarter_turns_ccw,
        geometry.mirror_axis,
        geometry.mirror_before_rotation,
    )
    .ok()?;
    if (sw, sh) != (hw, hh) || sw < 4 || sh < 4 {
        return None;
    }

    let mut sdr_luma = linear_rec2020_luminance(&sdr_oriented).ok()?;
    let mut hdr_luma = linear_rec2020_luminance(&hdr_oriented).ok()?;
    let mut still_size = (sw as usize, sh as usize);

    let still_time = read_live_photo_still_time(movie).ok().flatten();
    let still_frame_index = find_still_frame_index(timescale, boundaries, still_time);

    // If video frames are in coded (rotated) orientation while the still is upright,
    // test 90° CW and 270° CW rotations and adopt the better-correlated orientation.
    let (vw, vh) = video_size;
    if (still_size.0 > still_size.1) != (vw > vh) {
        if let Some(frame_rgb) = video_frames.get(still_frame_index) {
            if let Ok(video_luma) = linear_rec2020_luminance(frame_rgb) {
                let (s90, sz90) = rotate_luma_90_cw(&sdr_luma, still_size.0, still_size.1);
                let (h90, _) = rotate_luma_90_cw(&hdr_luma, still_size.0, still_size.1);
                let (s270, sz270) = rotate_luma_270_cw(&sdr_luma, still_size.0, still_size.1);
                let (h270, _) = rotate_luma_270_cw(&hdr_luma, still_size.0, still_size.1);
                let c90 = luma_ncc_resized(&s90, sz90, &video_luma, video_size);
                let c270 = luma_ncc_resized(&s270, sz270, &video_luma, video_size);
                if c90 >= c270 {
                    sdr_luma = s90;
                    hdr_luma = h90;
                    still_size = sz90;
                } else {
                    sdr_luma = s270;
                    hdr_luma = h270;
                    still_size = sz270;
                }
            }
        }
    }

    Some(OwnedStillSceneAnchor {
        sdr_luma,
        hdr_luma,
        still_size,
        still_frame_index,
    })
}

/// Run the full shared Rust P1 + P2 + P3 + P4 + optional P5 Mode B pipeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_live_style_clip(
    video_frames: &[Vec<f32>],
    video_size: (usize, usize),
    raw_mattes: &LiveRawMattes,
    per_frame_faces: &[Vec<AppleLiveFaceAttitude>],
    still_anchor: Option<&OwnedStillSceneAnchor>,
    apply_style: Option<AppleLiveStyleApplyParams>,
    override_styled_frames: Option<&[Vec<f32>]>,
) -> Result<LiveStyleComputedClip> {
    let n = video_frames.len();
    let (vw, vh) = video_size;
    if n == 0 || vw < 4 || vh < 4 {
        return Err(RuntimeError::new(
            CONTEXT,
            "live style clip requires non-empty frames >= 4x4",
        ));
    }
    if raw_mattes.person.len() != n
        || raw_mattes.skin.len() != n
        || raw_mattes.sky.len() != n
        || per_frame_faces.len() != n
    {
        return Err(RuntimeError::new(
            CONTEXT,
            "semantic matte or face observation frame counts do not match video frames",
        ));
    }

    // 1. Estimate video luma & frame-to-frame global similarity motion chain.
    let video_luma: Vec<Vec<[f32; 1]>> = video_frames
        .iter()
        .map(|rgb| {
            linear_rec2020_luminance(rgb).map_err(|error| RuntimeError::external(CONTEXT, error))
        })
        .collect::<Result<_>>()?;
    let motion = LiveVideoMotionChain::estimate(&video_luma, video_size)
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    // 2. P1: Temporal motion-compensated matte stabilization with occlusion gating
    // and edge refinement (preserves empty scenes without hallucinating masks).
    let matte_size = (raw_mattes.width, raw_mattes.height);
    let stabilized_person = stabilize_live_matte_sequence(
        &raw_mattes.person,
        matte_size,
        &video_luma,
        video_size,
        &motion,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let stabilized_skin = stabilize_live_matte_sequence(
        &raw_mattes.skin,
        matte_size,
        &video_luma,
        video_size,
        &motion,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;
    let stabilized_sky = stabilize_live_matte_sequence(
        &raw_mattes.sky,
        matte_size,
        &video_luma,
        video_size,
        &motion,
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    // 3. P2: Joint still+video low-frequency scene-linear reconstruction using
    // stabilized semantic guides and optional still HDR anchor.
    let guides: Vec<LiveFrameSemanticGuides<'_>> = (0..n)
        .map(|t| LiveFrameSemanticGuides {
            person: Some(stabilized_person[t].as_slice()),
            skin: Some(stabilized_skin[t].as_slice()),
            sky: Some(stabilized_sky[t].as_slice()),
            size: matte_size,
        })
        .collect();
    let anchor_ref = still_anchor.map(OwnedStillSceneAnchor::as_ref);
    let recon = reconstruct_live_scene_sequence(
        video_frames,
        video_size,
        anchor_ref.as_ref(),
        Some(&guides),
    )
    .map_err(|error| RuntimeError::external(CONTEXT, error))?;

    let still_frame_index = still_anchor.map(|a| a.still_frame_index);

    // 4. P4: Per-frame TextureStyle metadata from observed face attitudes.
    let texture_properties: Vec<Vec<u8>> = per_frame_faces
        .iter()
        .map(|faces| {
            apple_live_texture_metadata_for_frame(faces)
                .map_err(|error| RuntimeError::external(CONTEXT, error))
        })
        .collect::<Result<_>>()?;

    // 5. P3 (Mode A) or P5 (Mode B non-bypass active style application).
    if let Some(params) = apply_style {
        // Compute or validate styled frames for Mode B.
        let styled_frames: Vec<Vec<f32>> = if let Some(external) = override_styled_frames {
            if external.len() != n {
                return Err(RuntimeError::new(
                    CONTEXT,
                    "external styled frame count does not match video frames",
                ));
            }
            external.to_vec()
        } else {
            video_frames
                .iter()
                .map(|frame| {
                    apple_live_apply_portable_style(frame, vw, vh, params)
                        .map_err(|error| RuntimeError::external(CONTEXT, error))
                })
                .collect::<Result<_>>()?
        };

        let exposure_plan =
            estimate_live_clip_exposure_and_gain(&recon.scene_rgb_frames, video_frames, None)
                .map_err(|error| RuntimeError::external(CONTEXT, error))?;

        let mut thumbnail_rgb16 = Vec::with_capacity(n);
        let mut style_properties = Vec::with_capacity(n);
        let mut delta_rgb16 = Vec::with_capacity(n);
        let mut prev_curve: Option<[f64; 256]> = None;
        let mut max_replay_rmse = 0.0_f64;

        for t in 0..n {
            let reverse = apple_live_learn_reverse_key1_and_delta(
                &styled_frames[t],
                &video_frames[t],
                vw,
                vh,
            )
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
            max_replay_rmse = max_replay_rmse.max(reverse.full_replay_rmse);

            let (frame_style, curve) = apple_live_non_bypass_frame_style(
                &recon.scene_rgb_frames[t],
                &video_frames[t],
                exposure_plan.storage_exposure[t],
                exposure_plan.base_gain[t],
                reverse.key1_bytes,
                prev_curve.as_ref(),
            )
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
            prev_curve = Some(curve);
            thumbnail_rgb16.push(frame_style.apple_log_codes);
            style_properties.push(frame_style.metadata);
            delta_rgb16.push(reverse.delta_rgb16);
        }

        let controls = AppleLiveStyleControls {
            bypassed: false,
            cast: params.cast.quicktime_cast_id(),
            tone: params.tone,
            color: params.color,
            intensity: params.intensity,
            ..AppleLiveStyleControls::default()
        };

        Ok(LiveStyleComputedClip {
            stabilized_person,
            stabilized_skin,
            stabilized_sky,
            thumbnail_rgb16,
            style_properties,
            texture_properties,
            delta_rgb16: Some(delta_rgb16),
            controls,
            still_anchor_used: recon.still_anchor_used,
            still_registration_correlation: recon.still_registration_correlation,
            mode_b_max_replay_rmse: Some(max_replay_rmse),
        })
    } else {
        // Mode A (`bypassed = 1`): decoupled exposure/base-gain + regularized monotone GTC.
        let frames = apple_live_clip_styles(
            &recon.scene_rgb_frames,
            video_frames,
            None,
            still_frame_index,
        )
        .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let mut thumbnail_rgb16 = Vec::with_capacity(n);
        let mut style_properties = Vec::with_capacity(n);
        for frame in frames {
            thumbnail_rgb16.push(frame.apple_log_codes);
            style_properties.push(frame.metadata);
        }
        Ok(LiveStyleComputedClip {
            stabilized_person,
            stabilized_skin,
            stabilized_sky,
            thumbnail_rgb16,
            style_properties,
            texture_properties,
            delta_rgb16: None,
            controls: AppleLiveStyleControls::default(),
            still_anchor_used: recon.still_anchor_used,
            still_registration_correlation: recon.still_registration_correlation,
            mode_b_max_replay_rmse: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xdremux_engine::{parse_binary_plist, AppleLiveStyleCast, APPLE_LIVE_KEY1_BYTE_COUNT};

    fn synthetic_video_clip(frames: usize, w: usize, h: usize) -> Vec<Vec<f32>> {
        (0..frames)
            .map(|t| {
                let mut rgb = Vec::with_capacity(w * h * 3);
                for y in 0..h {
                    for x in 0..w {
                        let u = (x as f32 + t as f32 * 0.5) / w as f32;
                        let v = y as f32 / h as f32;
                        let wave = 0.25 + 0.15 * (u * 12.0).sin() * (v * 9.0).cos();
                        let r = (wave + 0.15 * u).clamp(0.02, 1.5);
                        let g = (wave + 0.10 * v).clamp(0.02, 1.5);
                        let b = (wave + 0.05 * (1.0 - u)).clamp(0.02, 1.5);
                        rgb.extend_from_slice(&[r, g, b]);
                    }
                }
                rgb
            })
            .collect()
    }

    #[test]
    fn shared_core_computes_mode_a_and_mode_b_end_to_end() {
        let (w, h) = (64, 48);
        let frames = synthetic_video_clip(4, w, h);
        let empty = vec![vec![0_u8; w * h]; 4];
        let mut sky = vec![vec![0_u8; w * h]; 4];
        for m in &mut sky {
            for y in 0..h / 3 {
                for x in 0..w {
                    m[y * w + x] = 220;
                }
            }
        }
        let raw_mattes = LiveRawMattes {
            width: w,
            height: h,
            person: empty.clone(),
            skin: empty,
            sky,
        };
        let faces = vec![
            vec![AppleLiveFaceAttitude {
                bbox_xywh: [0.3, 0.2, 0.2, 0.3],
                confidence: 0.95,
                pitch_deg: 2.0,
                yaw_deg: -5.0,
                roll_deg: 1.0,
            }];
            4
        ];

        // Mode A
        let mode_a =
            compute_live_style_clip(&frames, (w, h), &raw_mattes, &faces, None, None, None)
                .expect("Mode A clip should succeed");
        assert!(mode_a.controls.bypassed);
        assert!(mode_a.delta_rgb16.is_none());
        assert_eq!(mode_a.style_properties.len(), 4);
        assert_eq!(mode_a.texture_properties.len(), 4);
        assert!(mode_a
            .stabilized_person
            .iter()
            .all(|m| m.iter().all(|&v| v == 0)));
        assert!(mode_a.stabilized_sky[0].iter().any(|&v| v > 180));

        // Mode B
        let params = AppleLiveStyleApplyParams {
            cast: AppleLiveStyleCast::Amber,
            tone: -0.25,
            color: 0.3,
            intensity: 0.9,
        };
        let mode_b = compute_live_style_clip(
            &frames,
            (w, h),
            &raw_mattes,
            &faces,
            None,
            Some(params),
            None,
        )
        .expect("Mode B clip should succeed");
        assert!(!mode_b.controls.bypassed);
        assert_eq!(
            mode_b.controls.cast,
            AppleLiveStyleCast::Amber.quicktime_cast_id()
        );
        assert_eq!(mode_b.delta_rgb16.as_ref().unwrap().len(), 4);
        assert!(mode_b.mode_b_max_replay_rmse.unwrap() < 0.005);

        // Verify Key 1 (1,152 bytes) is present in Mode B smartstyle-info binary plist
        let plist = parse_binary_plist(&mode_b.style_properties[0]).unwrap();
        let xdremux_engine::AppleTextureValue::Dictionary(dict) = plist else {
            panic!("expected plist dict");
        };
        let key1 = dict.get("1").expect("Mode B plist must contain key '1'");
        let xdremux_engine::AppleTextureValue::Data(bytes) = key1 else {
            panic!("expected key 1 binary data");
        };
        assert_eq!(bytes.len(), APPLE_LIVE_KEY1_BYTE_COUNT);
    }
}
