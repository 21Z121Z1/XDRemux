//! Live Photo Photographic Styles & Texture Styles engine policy (P3, P4, P5).
//!
//! Owns deterministic parameter estimation, constrained Global Tone Curve
//! optimization, dynamic per-frame Texture metadata serialization, portable
//! forward style rendering, and Mode B `4×3×4×4×3` FP16 video Key 1 reverse
//! learning with quantized-residual StyleDeltaMap computation.

use std::collections::BTreeMap;

use xdremux_format::f16;

use crate::apple_photographic_styles::{serialize_binary_plist, PlistValue};
use crate::{
    apple_style_linear_thumbnail_codes, apple_style_monotonic_global_tone_curve,
    apple_texture_tuning_profile, AppleStyleDataError,
};

pub const APPLE_LIVE_KEY1_GRID_W: usize = 4;
pub const APPLE_LIVE_KEY1_GRID_H: usize = 3;
pub const APPLE_LIVE_KEY1_PLANES: usize = 4;
pub const APPLE_LIVE_KEY1_TERMS: usize = 4;
pub const APPLE_LIVE_KEY1_CHANNELS: usize = 3;
pub const APPLE_LIVE_KEY1_VALUE_COUNT: usize = APPLE_LIVE_KEY1_GRID_W
    * APPLE_LIVE_KEY1_GRID_H
    * APPLE_LIVE_KEY1_PLANES
    * APPLE_LIVE_KEY1_TERMS
    * APPLE_LIVE_KEY1_CHANNELS;
pub const APPLE_LIVE_KEY1_BYTE_COUNT: usize = APPLE_LIVE_KEY1_VALUE_COUNT * 2;

/// Delta-map linear residual scale: `code = clamp(0.5 + residual / (2 * RANGE), 0, 1)`.
pub const APPLE_LIVE_DELTA_LINEAR_RANGE: f32 = 0.5;

#[derive(Debug, Clone, PartialEq)]
pub struct AppleLiveFrameStyle {
    pub apple_log_codes: Vec<u16>,
    pub metadata: Vec<u8>,
    pub storage_exposure: f32,
    pub base_gain: f32,
    pub key1_bytes: Option<Vec<u8>>,
}

/// Decoupled per-frame Key 4 (`storage_exposure`) and Key `h` (`base_gain`)
/// schedule for a Live Photo clip (P3).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveClipExposurePlan {
    pub storage_exposure: Vec<f32>,
    pub base_gain: Vec<f32>,
}

/// Regularized, monotone 256-node + terminal-node Global Tone Curve (Key 3).
#[derive(Debug, Clone, PartialEq)]
pub struct AppleLiveConstrainedGtc {
    pub data: Vec<u8>,
    pub linear_nodes: [f64; 256],
    pub fit_rmse: f64,
}

/// Measured per-face attitude & bounding box for dynamic `texturestyle-info` (P4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppleLiveFaceAttitude {
    /// Upright normalized `[x, y, width, height]` in `[0, 1]`.
    pub bbox_xywh: [f64; 4],
    pub confidence: f64,
    pub pitch_deg: f64,
    pub yaw_deg: f64,
    pub roll_deg: f64,
}

/// Named Apple Photographic Style casts for Mode B active style application (P5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppleLiveStyleCast {
    Standard,
    Amber,
    Gold,
    RoseGold,
    Neutral,
    CoolRose,
    Vibrant,
    Natural,
    Luminous,
    Dramatic,
    Quiet,
    Cozy,
    Ethereal,
    MutedBw,
    StarkBw,
}

impl AppleLiveStyleCast {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" => Ok(Self::Standard),
            "amber" => Ok(Self::Amber),
            "gold" => Ok(Self::Gold),
            "rose-gold" | "rosegold" => Ok(Self::RoseGold),
            "neutral" => Ok(Self::Neutral),
            "cool-rose" | "coolrose" => Ok(Self::CoolRose),
            "vibrant" => Ok(Self::Vibrant),
            "natural" => Ok(Self::Natural),
            "luminous" => Ok(Self::Luminous),
            "dramatic" => Ok(Self::Dramatic),
            "quiet" => Ok(Self::Quiet),
            "cozy" => Ok(Self::Cozy),
            "ethereal" => Ok(Self::Ethereal),
            "muted-bw" | "mutedbw" => Ok(Self::MutedBw),
            "stark-bw" | "starkbw" => Ok(Self::StarkBw),
            other => Err(format!("unsupported Photographic Style cast '{other}'")),
        }
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Amber => "Amber",
            Self::Gold => "Gold",
            Self::RoseGold => "RoseGold",
            Self::Neutral => "Neutral",
            Self::CoolRose => "CoolRose",
            Self::Vibrant => "Vibrant",
            Self::Natural => "Natural",
            Self::Luminous => "Luminous",
            Self::Dramatic => "Dramatic",
            Self::Quiet => "Quiet",
            Self::Cozy => "Cozy",
            Self::Ethereal => "Ethereal",
            Self::MutedBw => "MutedBW",
            Self::StarkBw => "StarkBW",
        }
    }

    /// QuickTime `com.apple.quicktime.smartstyle.cast` integer code.
    pub fn quicktime_cast_id(self) -> u64 {
        match self {
            Self::Standard => 1,
            Self::Amber => 2,
            Self::Gold => 3,
            Self::RoseGold => 4,
            Self::Neutral => 5,
            Self::CoolRose => 6,
            Self::Vibrant => 7,
            Self::Natural => 8,
            Self::Luminous => 9,
            Self::Dramatic => 10,
            Self::Quiet => 11,
            Self::Cozy => 12,
            Self::Ethereal => 13,
            Self::MutedBw => 14,
            Self::StarkBw => 15,
        }
    }
}

/// Parameters for Mode B active style application (`bypassed = 0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppleLiveStyleApplyParams {
    pub cast: AppleLiveStyleCast,
    /// Tone bias in `[-1.0, 1.0]`.
    pub tone: f32,
    /// Color bias in `[-1.0, 1.0]`.
    pub color: f32,
    /// Style cast intensity in `[0.0, 1.0]`.
    pub intensity: f32,
}

impl Default for AppleLiveStyleApplyParams {
    fn default() -> Self {
        Self {
            cast: AppleLiveStyleCast::Standard,
            tone: 0.0,
            color: 0.0,
            intensity: 1.0,
        }
    }
}

/// Learned Mode B per-frame reverse Key 1 (`4×3×4×4×3` FP16 = 1,152 bytes) and
/// quantized-Key-1 residual `StyleDeltaMap` (P5).
#[derive(Debug, Clone, PartialEq)]
pub struct AppleLiveReverseStyleFrame {
    /// Serialized 576 IEEE-754 `f16` little-endian coefficients (1,152 bytes).
    pub key1_bytes: Vec<u8>,
    /// Exact floating-point residual `unstyled - eval(styled, quantized_key1)` (`w * h * 3`).
    pub delta_rgb_f32: Vec<f32>,
    /// Encoded 16-bit RGB codes for the Delta Map auxiliary track (`w * h * 3`).
    pub delta_rgb16: Vec<u16>,
    /// RMSE between `styled` and `unstyled` before reversal.
    pub styled_rmse: f64,
    /// RMSE after applying quantized FP16 Key 1 alone.
    pub key1_only_rmse: f64,
    /// RMSE after applying quantized FP16 Key 1 + quantized `delta_rgb16`.
    pub full_replay_rmse: f64,
}

/// Legacy single-frame Mode A helper preserved for existing callers and tests.
/// Uses one clip-wide storage exposure with `h = 1.0`.
pub fn apple_live_frame_style(
    linear_rec2020: &[f32],
    storage_exposure: f32,
) -> Result<AppleLiveFrameStyle, AppleStyleDataError> {
    let apple_log_codes = apple_style_linear_thumbnail_codes(linear_rec2020, storage_exposure)?;
    let reference: Vec<_> = linear_rec2020
        .iter()
        .map(|channel| (channel / storage_exposure).clamp(0.0, 1.0))
        .collect();
    let output: Vec<_> = linear_rec2020
        .iter()
        .map(|channel| channel.clamp(0.0, 1.0))
        .collect();
    let curve = apple_style_monotonic_global_tone_curve(&reference, &output)?;
    let metadata = serialize_binary_plist(PlistValue::Dictionary(BTreeMap::from([
        ("0".into(), PlistValue::Integer(16)),
        ("3".into(), PlistValue::Data(curve.data)),
        ("4".into(), PlistValue::Real(f64::from(storage_exposure))),
        ("5".into(), PlistValue::Integer(2)),
        ("h".into(), PlistValue::Real(1.0)),
    ])))?;
    Ok(AppleLiveFrameStyle {
        apple_log_codes,
        metadata,
        storage_exposure,
        base_gain: 1.0,
        key1_bytes: None,
    })
}

fn srgb_encode_scalar(linear: f64) -> f64 {
    let linear = linear.clamp(0.0, 1.0);
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_decode_scalar(encoded: f64) -> f64 {
    let encoded = encoded.clamp(0.0, 1.0);
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

fn percentile_sorted(sorted: &[f32], q: f64) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = (pos - lo as f64) as f32;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

/// Estimate decoupled per-frame storage exposure (Key 4) and Base Gain (Key `h`)
/// across a Live Photo clip (P3).
///
/// Unlike a single clip-wide max RGB, this uses robust highlight percentiles
/// (`P99.5` guarded against isolated specular spikes) and models Base Gain `h`
/// separately from the scene-to-display highlight compression ratio, applying
/// bidirectional temporal smoothing and Apple-compatible quantization hysteresis
/// so Key 4 and Key `h` can evolve cleanly and independently without flicker.
pub fn estimate_live_clip_exposure_and_gain(
    scene_frames: &[Vec<f32>],
    rendered_frames: &[Vec<f32>],
    still_anchor_h: Option<f32>,
) -> Result<LiveClipExposurePlan, AppleStyleDataError> {
    let n = scene_frames.len();
    if n == 0 || n != rendered_frames.len() {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }
    let mut raw_k4 = Vec::with_capacity(n);
    let mut raw_h = Vec::with_capacity(n);

    for (scene, rendered) in scene_frames.iter().zip(rendered_frames) {
        if scene.is_empty()
            || scene.len() != rendered.len()
            || !scene.len().is_multiple_of(3)
            || scene.iter().any(|v| !v.is_finite())
            || rendered.iter().any(|v| !v.is_finite())
        {
            return Err(AppleStyleDataError::InvalidRasterPair);
        }
        let mut scene_peaks: Vec<f32> = scene
            .as_chunks::<3>()
            .0
            .iter()
            .map(|px| px[0].max(px[1]).max(px[2]).max(0.0))
            .collect();
        let mut rend_peaks: Vec<f32> = rendered
            .as_chunks::<3>()
            .0
            .iter()
            .map(|px| px[0].max(px[1]).max(px[2]).max(0.0))
            .collect();
        scene_peaks.sort_by(|a, b| a.total_cmp(b));
        rend_peaks.sort_by(|a, b| a.total_cmp(b));

        let p95_scene = percentile_sorted(&scene_peaks, 0.95);
        let p995_scene = percentile_sorted(&scene_peaks, 0.995);
        let p999_scene = percentile_sorted(&scene_peaks, 0.999);
        let max_scene = *scene_peaks.last().unwrap_or(&1.0);
        // Robust exposure: cover P99.5 + guarded specular headroom without
        // letting a lone 10x specular glint crush the entire clip's scale.
        let robust_peak = p995_scene
            .max(p999_scene.min(p995_scene * 1.35))
            .max(max_scene.min(p995_scene * 1.50))
            .max(1.0);
        let k4 = (robust_peak * 1.05).clamp(1.0, 32.0);
        raw_k4.push(k4);

        let p95_rend = percentile_sorted(&rend_peaks, 0.95).max(1e-3);
        let compression = (p95_scene / p95_rend).clamp(0.75, 4.0);
        // Base gain `h` captures the scene-vs-display highlight scaling separately
        // from storage exposure; when a still anchor supplies its calibrated h,
        // stay gently anchored while tracking clip-local exposure shifts.
        let base_h = if let Some(anchor_h) = still_anchor_h.filter(|v| v.is_finite() && *v > 0.1) {
            (anchor_h / compression.sqrt()).clamp(0.45, 1.80)
        } else {
            // Neutral calibration around 1.0 scaled gently by highlight compression
            // so SDR-like frames stay near 1.0 and HDR-expanded frames settle near
            // Apple's ~0.5..1.0 operating band without hardcoding 0.5.
            (1.0 / compression.powf(0.35)).clamp(0.45, 1.50)
        };
        raw_h.push(base_h);
    }

    // Bidirectional exponential temporal smoothing so exposure & gain track
    // real AE transitions without frame-to-frame jitter.
    let smooth_series = |values: &[f32], alpha: f32| -> Vec<f32> {
        let mut fwd = vec![0.0_f32; values.len()];
        fwd[0] = values[0];
        for i in 1..values.len() {
            fwd[i] = alpha * values[i] + (1.0 - alpha) * fwd[i - 1];
        }
        let mut bwd = vec![0.0_f32; values.len()];
        bwd[values.len() - 1] = values[values.len() - 1];
        for i in (0..values.len() - 1).rev() {
            bwd[i] = alpha * values[i] + (1.0 - alpha) * bwd[i + 1];
        }
        fwd.iter().zip(&bwd).map(|(&a, &b)| 0.5 * (a + b)).collect()
    };

    let k4_smooth = smooth_series(&raw_k4, 0.25);
    let h_smooth = smooth_series(&raw_h, 0.18);

    // Apple-style discrete stepping with hysteresis: Key 4 on 1/65 steps,
    // Key h on 1/512 steps (with deadband so static clips stay rock-steady).
    let mut storage_exposure: Vec<f32> = Vec::with_capacity(n);
    let mut base_gain: Vec<f32> = Vec::with_capacity(n);
    for i in 0..n {
        let q_k4 = ((k4_smooth[i] * 65.0).round() / 65.0).clamp(1.0, 32.0);
        let q_h = ((h_smooth[i] * 512.0).round() / 512.0).clamp(0.45, 1.80);
        let k4_final = match storage_exposure.last().copied() {
            Some(prev) if (q_k4 - prev).abs() < 0.04 => prev,
            _ => q_k4,
        };
        let h_final = match base_gain.last().copied() {
            Some(prev) if (q_h - prev).abs() < 0.004 => prev,
            _ => q_h,
        };
        storage_exposure.push(k4_final);
        base_gain.push(h_final);
    }

    Ok(LiveClipExposurePlan {
        storage_exposure,
        base_gain,
    })
}

/// Fit a constrained, smooth, temporally-consistent monotone Global Tone Curve
/// (Key 3) mapping `L_scene / storage_exposure -> L_rendered` (P3).
///
/// Minimizes data fidelity + 2nd-derivative smoothness + temporal continuity +
/// optional still-anchor consistency, projected onto the monotone cone via PAV.
/// When `extrapolate_terminal_node` is true, the 257th word in the 516-byte
/// table is linearly extrapolated from nodes `[254, 255]` (clamped to `65534`),
/// matching native iPhone curves where the final two words differ.
pub fn fit_live_constrained_global_tone_curve(
    scene_rgb: &[f32],
    rendered_rgb: &[f32],
    storage_exposure: f32,
    prev_curve: Option<&[f64; 256]>,
    anchor_curve: Option<&[f64; 256]>,
    extrapolate_terminal_node: bool,
) -> Result<AppleLiveConstrainedGtc, AppleStyleDataError> {
    if scene_rgb.is_empty()
        || scene_rgb.len() != rendered_rgb.len()
        || !scene_rgb.len().is_multiple_of(3)
        || !storage_exposure.is_finite()
        || storage_exposure <= 0.0
    {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }
    const N: usize = 256;
    let mut sums = [0.0_f64; N];
    let mut counts = [0.0_f64; N];
    let inv_exp = 1.0_f64 / f64::from(storage_exposure);
    for (&s, &r) in scene_rgb.iter().zip(rendered_rgb) {
        if !s.is_finite() || !r.is_finite() {
            return Err(AppleStyleDataError::InvalidRasterPair);
        }
        let x = (f64::from(s) * inv_exp).clamp(0.0, 1.0);
        let y = f64::from(r).clamp(0.0, 1.0);
        let bin = (x * 255.0).round().clamp(0.0, 255.0) as usize;
        sums[bin] += y;
        counts[bin] += 1.0;
    }

    let populated: Vec<usize> = (0..N).filter(|&i| counts[i] > 0.0).collect();
    if populated.is_empty() {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }

    // Initialize observed means & linearly interpolate empty bins.
    let mut target = [0.0_f64; N];
    for i in 0..N {
        if counts[i] > 0.0 {
            target[i] = sums[i] / counts[i];
        } else {
            let left = populated.iter().copied().rev().find(|&p| p < i);
            let right = populated.iter().copied().find(|&p| p > i);
            target[i] = match (left, right) {
                (Some(l), Some(r)) => {
                    let t = (i - l) as f64 / (r - l) as f64;
                    (sums[l] / counts[l]) * (1.0 - t) + (sums[r] / counts[r]) * t
                }
                (Some(l), None) => sums[l] / counts[l],
                (None, Some(r)) => sums[r] / counts[r],
                (None, None) => 0.0,
            };
        }
    }

    // Normalize per-bin data weights so smoothness & temporal terms are scale-invariant.
    let mean_count = (counts.iter().sum::<f64>() / populated.len() as f64).max(1.0);
    let data_w: Vec<f64> = counts
        .iter()
        .map(|&c| {
            if c > 0.0 {
                (c / mean_count).clamp(0.25, 4.0)
            } else {
                0.05
            }
        })
        .collect();

    // Constrained optimization: data + 1st/2nd derivative smoothness + temporal + anchor.
    let lambda_s1 = 0.35_f64;
    let lambda_s2 = 0.60_f64;
    let lambda_t = if prev_curve.is_some() { 0.30_f64 } else { 0.0 };
    let lambda_a = if anchor_curve.is_some() {
        0.15_f64
    } else {
        0.0
    };

    let mut c = target;
    for _ in 0..24 {
        let prev_iter = c;
        for i in 0..N {
            let mut num = data_w[i] * target[i];
            let mut den = data_w[i];
            if let Some(p) = prev_curve {
                num += lambda_t * p[i];
                den += lambda_t;
            }
            if let Some(a) = anchor_curve {
                num += lambda_a * a[i];
                den += lambda_a;
            }
            if i > 0 {
                num += lambda_s1 * prev_iter[i - 1];
                den += lambda_s1;
            }
            if i + 1 < N {
                num += lambda_s1 * prev_iter[i + 1];
                den += lambda_s1;
            }
            if i > 0 && i + 1 < N {
                // Curvature penalty: pull c[i] toward midpoint of neighbors.
                num += lambda_s2 * 0.5 * (prev_iter[i - 1] + prev_iter[i + 1]);
                den += lambda_s2;
            }
            c[i] = (num / den.max(1e-9)).clamp(0.0, 1.0);
        }
    }

    // Weighted Pool-Adjacent-Violators monotone projection.
    #[derive(Clone, Copy)]
    struct Block {
        lo: usize,
        hi: usize,
        w: f64,
        wy: f64,
    }
    let mut blocks: Vec<Block> = Vec::with_capacity(N);
    for i in 0..N {
        let w = data_w[i].max(0.05);
        blocks.push(Block {
            lo: i,
            hi: i,
            w,
            wy: w * c[i],
        });
        while blocks.len() >= 2 {
            let b_r = blocks[blocks.len() - 1];
            let b_l = blocks[blocks.len() - 2];
            if b_l.wy / b_l.w <= b_r.wy / b_r.w {
                break;
            }
            blocks.pop();
            let merged = blocks.last_mut().unwrap();
            merged.hi = b_r.hi;
            merged.w += b_r.w;
            merged.wy += b_r.wy;
        }
    }
    let mut mono = [0.0_f64; N];
    for b in blocks {
        let mean = (b.wy / b.w).clamp(0.0, 1.0);
        for slot in &mut mono[b.lo..=b.hi] {
            *slot = mean;
        }
    }

    // Serialize 516-byte Apple GTC (u16 count = 257, 256 sRGB u16 nodes, 1 terminal u16).
    let mut data = Vec::with_capacity(516);
    data.extend_from_slice(&257_u16.to_le_bytes());
    let mut encoded_nodes = [0_u16; N];
    for (i, &lin) in mono.iter().enumerate() {
        let enc = (srgb_encode_scalar(lin) * 65_534.0)
            .round()
            .clamp(0.0, 65_534.0) as u16;
        encoded_nodes[i] = enc;
        data.extend_from_slice(&enc.to_le_bytes());
    }
    let terminal = if extrapolate_terminal_node {
        let n254 = i32::from(encoded_nodes[254]);
        let n255 = i32::from(encoded_nodes[255]);
        let step = (n255 - n254).max(1);
        (n255 + step).clamp(n255, 65_534) as u16
    } else {
        encoded_nodes[255]
    };
    data.extend_from_slice(&terminal.to_le_bytes());

    let mut linear_nodes = [0.0_f64; N];
    for (i, &code) in encoded_nodes.iter().enumerate() {
        linear_nodes[i] = srgb_decode_scalar(f64::from(code) / 65_535.0);
    }
    let mut sq_err = 0.0_f64;
    for (&s, &r) in scene_rgb.iter().zip(rendered_rgb) {
        let x = (f64::from(s) * inv_exp).clamp(0.0, 1.0) * 255.0;
        let lo = (x.floor() as usize).min(255);
        let hi = (lo + 1).min(255);
        let frac = x - lo as f64;
        let pred = linear_nodes[lo] * (1.0 - frac) + linear_nodes[hi] * frac;
        let err = pred - f64::from(r).clamp(0.0, 1.0);
        sq_err += err * err;
    }
    let fit_rmse = (sq_err / scene_rgb.len() as f64).sqrt();

    Ok(AppleLiveConstrainedGtc {
        data,
        linear_nodes,
        fit_rmse,
    })
}

/// Build Mode A (`bypassed = 1`) Live Photo styles for an entire clip using
/// joint scene-linear frames, decoupled Key 4 / Key `h`, and temporally
/// constrained GTC fitting (P2 + P3).
pub fn apple_live_clip_styles(
    scene_frames: &[Vec<f32>],
    rendered_frames: &[Vec<f32>],
    still_anchor_h: Option<f32>,
    still_frame_index: Option<usize>,
) -> Result<Vec<AppleLiveFrameStyle>, AppleStyleDataError> {
    let plan = estimate_live_clip_exposure_and_gain(scene_frames, rendered_frames, still_anchor_h)?;
    let n = scene_frames.len();
    let anchor_curve = if let Some(idx) = still_frame_index.filter(|&i| i < n) {
        Some(
            fit_live_constrained_global_tone_curve(
                &scene_frames[idx],
                &rendered_frames[idx],
                plan.storage_exposure[idx],
                None,
                None,
                true,
            )?
            .linear_nodes,
        )
    } else {
        None
    };

    let mut out = Vec::with_capacity(n);
    let mut prev_curve: Option<[f64; 256]> = None;
    for i in 0..n {
        let k4 = plan.storage_exposure[i];
        let h = plan.base_gain[i];
        // Consumer decodes LinearThumbnail as `apple_log_inverse(code) * (k4 * h)`,
        // then applies `base_gain = h` so the GTC input domain is `L_scene / k4`.
        let thumb_exposure = (k4 * h).max(1e-3);
        let apple_log_codes = apple_style_linear_thumbnail_codes(&scene_frames[i], thumb_exposure)?;
        let gtc = fit_live_constrained_global_tone_curve(
            &scene_frames[i],
            &rendered_frames[i],
            k4,
            prev_curve.as_ref(),
            anchor_curve.as_ref(),
            true,
        )?;
        prev_curve = Some(gtc.linear_nodes);
        let metadata = serialize_binary_plist(PlistValue::Dictionary(BTreeMap::from([
            ("0".into(), PlistValue::Integer(16)),
            ("3".into(), PlistValue::Data(gtc.data)),
            ("4".into(), PlistValue::Real(f64::from(k4))),
            ("5".into(), PlistValue::Integer(2)),
            ("h".into(), PlistValue::Real(f64::from(h))),
        ])))?;
        out.push(AppleLiveFrameStyle {
            apple_log_codes,
            metadata,
            storage_exposure: k4,
            base_gain: h,
            key1_bytes: None,
        });
    }
    Ok(out)
}

/// Build neutral empty-people Texture metadata (backward-compatible helper).
pub fn apple_live_texture_metadata() -> Result<Vec<u8>, AppleStyleDataError> {
    apple_live_texture_metadata_for_frame(&[])
}

/// Build per-frame `texturestyle-info` binary plist (P4).
///
/// When no faces are observed in the frame, emits an empty
/// `TextureStyleFaceAttitudeMetadata` array. When faces are observed, writes
/// validated measured pose & normalized box geometry without fabricating
/// missing fields.
pub fn apple_live_texture_metadata_for_frame(
    faces: &[AppleLiveFaceAttitude],
) -> Result<Vec<u8>, AppleStyleDataError> {
    let tuning = apple_texture_tuning_profile();
    let text = |s: &str| PlistValue::String(s.to_string());
    let mut face_entries = Vec::with_capacity(faces.len());
    for (idx, face) in faces.iter().enumerate() {
        let finite = face.confidence.is_finite()
            && face.pitch_deg.is_finite()
            && face.yaw_deg.is_finite()
            && face.roll_deg.is_finite()
            && face.bbox_xywh.iter().all(|v| v.is_finite());
        if !finite
            || face.pitch_deg.abs() > 360.0
            || face.yaw_deg.abs() > 360.0
            || face.roll_deg.abs() > 360.0
        {
            return Err(AppleStyleDataError::InvalidPropertyListInput);
        }
        face_entries.push(PlistValue::Dictionary(BTreeMap::from([
            ("FaceID".into(), PlistValue::Integer((idx + 1) as u64)),
            (
                "Confidence".into(),
                PlistValue::Real(face.confidence.clamp(0.0, 1.0)),
            ),
            ("Pitch".into(), PlistValue::Real(face.pitch_deg)),
            ("Yaw".into(), PlistValue::Real(face.yaw_deg)),
            ("Roll".into(), PlistValue::Real(face.roll_deg)),
            (
                "X".into(),
                PlistValue::Real(face.bbox_xywh[0].clamp(0.0, 1.0)),
            ),
            (
                "Y".into(),
                PlistValue::Real(face.bbox_xywh[1].clamp(0.0, 1.0)),
            ),
            (
                "Width".into(),
                PlistValue::Real(face.bbox_xywh[2].clamp(0.0, 1.0)),
            ),
            (
                "Height".into(),
                PlistValue::Real(face.bbox_xywh[3].clamp(0.0, 1.0)),
            ),
        ])));
    }
    serialize_binary_plist(PlistValue::Dictionary(BTreeMap::from([
        ("HardwareModel".into(), text(tuning.hardware_model)),
        ("PortType".into(), text(tuning.port_type)),
        ("CaptureMode".into(), text("LivePhoto")),
        ("Preset".into(), text("Standard")),
        (
            "TextureStylePeopleDataVersion".into(),
            PlistValue::Integer(3),
        ),
        (
            "TextureStyleFaceAttitudeMetadata".into(),
            PlistValue::Array(face_entries),
        ),
    ])))
}

/// Deterministic cross-platform forward Photographic Style transform for Mode B
/// on non-macOS hosts (P5).
///
/// Applies cast warmth/tint/saturation, tone contrast/gamma, and intensity
/// blending in linear Rec.2020 without altering spatial geometry.
pub fn apple_live_apply_portable_style(
    linear_rgb: &[f32],
    width: usize,
    height: usize,
    params: AppleLiveStyleApplyParams,
) -> Result<Vec<f32>, AppleStyleDataError> {
    let expected = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(3))
        .ok_or(AppleStyleDataError::InvalidRasterPair)?;
    if expected == 0
        || linear_rgb.len() != expected
        || !params.tone.is_finite()
        || !params.color.is_finite()
        || !params.intensity.is_finite()
    {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }
    let intensity = params.intensity.clamp(0.0, 1.0);
    let tone = params.tone.clamp(-1.0, 1.0);
    let color = params.color.clamp(-1.0, 1.0);

    // Cast presets: (warmth, tint, sat_boost, contrast_bias, monochrome)
    let (warmth, tint, sat_bias, contrast_bias, mono) = match params.cast {
        AppleLiveStyleCast::Standard => (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, false),
        AppleLiveStyleCast::Amber => (0.14, -0.02, 0.12, 0.04, false),
        AppleLiveStyleCast::Gold => (0.18, 0.03, 0.14, 0.06, false),
        AppleLiveStyleCast::RoseGold => (0.12, 0.08, 0.10, 0.03, false),
        AppleLiveStyleCast::Neutral => (0.0, 0.0, -0.06, -0.04, false),
        AppleLiveStyleCast::CoolRose => (-0.08, 0.07, 0.04, 0.02, false),
        AppleLiveStyleCast::Vibrant => (0.03, 0.01, 0.28, 0.10, false),
        AppleLiveStyleCast::Natural => (0.02, 0.0, 0.05, 0.02, false),
        AppleLiveStyleCast::Luminous => (0.04, 0.02, 0.08, -0.10, false),
        AppleLiveStyleCast::Dramatic => (-0.02, 0.0, 0.12, 0.24, false),
        AppleLiveStyleCast::Quiet => (-0.05, -0.02, -0.18, -0.06, false),
        AppleLiveStyleCast::Cozy => (0.10, 0.02, -0.04, -0.05, false),
        AppleLiveStyleCast::Ethereal => (0.02, 0.05, -0.12, -0.14, false),
        AppleLiveStyleCast::MutedBw => (0.0, 0.0, -1.0, -0.05, true),
        AppleLiveStyleCast::StarkBw => (0.0, 0.0, -1.0, 0.30, true),
    };

    let gamma = (1.0 - 0.35 * tone + 0.20 * contrast_bias).clamp(0.55, 1.65);
    let sat = if mono {
        0.0
    } else {
        (1.0 + 0.45 * color + sat_bias).clamp(0.0, 1.85)
    };
    let r_gain = (1.0 + warmth * 0.65).clamp(0.75, 1.30);
    let g_gain = (1.0 + tint * 0.35).clamp(0.80, 1.25);
    let b_gain = (1.0 - warmth * 0.65 + tint * 0.20).clamp(0.75, 1.30);

    let mut out = Vec::with_capacity(linear_rgb.len());
    for px in linear_rgb.as_chunks::<3>().0 {
        let (r0, g0, b0) = (px[0].max(0.0), px[1].max(0.0), px[2].max(0.0));
        if !r0.is_finite() || !g0.is_finite() || !b0.is_finite() {
            return Err(AppleStyleDataError::InvalidRasterPair);
        }
        // Tone gamma on luminance while preserving HDR ratios above 1.0 cleanly.
        let y0 = (0.2627 * r0 + 0.6780 * g0 + 0.0593 * b0).max(1e-6);
        let y_toned = if y0 <= 1.0 {
            y0.powf(gamma)
        } else {
            1.0 + (y0 - 1.0) * (1.0 + 0.15 * tone)
        };
        let luma_scale = (y_toned / y0).clamp(0.25, 3.0);
        let mut r = r0 * luma_scale;
        let mut g = g0 * luma_scale;
        let mut b = b0 * luma_scale;

        // Cast white-balance tint + saturation adjustment.
        r *= r_gain;
        g *= g_gain;
        b *= b_gain;
        let y1 = 0.2627 * r + 0.6780 * g + 0.0593 * b;
        r = (y1 + (r - y1) * sat).max(0.0);
        g = (y1 + (g - y1) * sat).max(0.0);
        b = (y1 + (b - y1) * sat).max(0.0);

        out.push((r0 + (r - r0) * intensity).max(0.0));
        out.push((g0 + (g - g0) * intensity).max(0.0));
        out.push((b0 + (b - b0) * intensity).max(0.0));
    }
    Ok(out)
}

fn live_plane_weights(r: f64, g: f64, b: f64) -> [f64; APPLE_LIVE_KEY1_PLANES] {
    // 4 smooth luminance-partition tent basis weights summing to 1.0.
    let y = (0.2627 * r + 0.6780 * g + 0.0593 * b).clamp(0.0, 1.0);
    let centers = [0.0_f64, 1.0 / 3.0, 2.0 / 3.0, 1.0];
    let width = 1.0 / 3.0;
    let mut w = [0.0_f64; APPLE_LIVE_KEY1_PLANES];
    let mut sum = 0.0;
    for (k, &c) in centers.iter().enumerate() {
        let v = (1.0 - (y - c).abs() / width).max(0.0);
        w[k] = v;
        sum += v;
    }
    if sum > 1e-12 {
        for v in &mut w {
            *v /= sum;
        }
    } else {
        w[0] = 1.0;
    }
    w
}

fn solve_4x4(mut a: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    for col in 0..4 {
        let mut pivot = col;
        let mut max_val = a[col][col].abs();
        for (row, r_vals) in a.iter().enumerate().skip(col + 1) {
            if r_vals[col].abs() > max_val {
                max_val = r_vals[col].abs();
                pivot = row;
            }
        }
        if max_val < 1e-12 {
            return None;
        }
        if pivot != col {
            a.swap(col, pivot);
            b.swap(col, pivot);
        }
        let diag = a[col][col];
        for row in (col + 1)..4 {
            let factor = a[row][col] / diag;
            if factor == 0.0 {
                continue;
            }
            for k in col..4 {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0_f64; 4];
    for row in (0..4).rev() {
        let mut sum = b[row];
        for k in (row + 1)..4 {
            sum -= a[row][k] * x[k];
        }
        x[row] = sum / a[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// Evaluate a serialized 1,152-byte (`4×3×4×4×3` FP16) video Key 1 reverse model
/// on `styled_rgb` (`width * height * 3`), using exact `f16` decoded weights.
pub fn apple_live_eval_reverse_key1(
    styled_rgb: &[f32],
    width: usize,
    height: usize,
    key1_bytes: &[u8],
) -> Result<Vec<f32>, AppleStyleDataError> {
    if key1_bytes.len() != APPLE_LIVE_KEY1_BYTE_COUNT {
        return Err(AppleStyleDataError::InvalidLength {
            actual: key1_bytes.len(),
            expected: APPLE_LIVE_KEY1_BYTE_COUNT,
        });
    }
    let expected = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(3))
        .ok_or(AppleStyleDataError::InvalidRasterPair)?;
    if expected == 0 || styled_rgb.len() != expected {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }

    // Unpack 576 f16 values: layout [gy][gx][plane][channel][term].
    let mut coeffs = vec![0.0_f64; APPLE_LIVE_KEY1_VALUE_COUNT];
    for (slot, word) in coeffs.iter_mut().zip(key1_bytes.as_chunks::<2>().0) {
        let v = f64::from(f16::from_le_bytes(*word).to_f32());
        if !v.is_finite() {
            return Err(AppleStyleDataError::InvalidBasisInput);
        }
        *slot = v;
    }

    let stride_plane = APPLE_LIVE_KEY1_CHANNELS * APPLE_LIVE_KEY1_TERMS;
    let stride_cell = APPLE_LIVE_KEY1_PLANES * stride_plane;
    let mut out = Vec::with_capacity(styled_rgb.len());

    for y in 0..height {
        let fy = ((y as f64 + 0.5) / height as f64) * (APPLE_LIVE_KEY1_GRID_H - 1) as f64;
        let gy0 = (fy.floor() as usize).min(APPLE_LIVE_KEY1_GRID_H - 1);
        let gy1 = (gy0 + 1).min(APPLE_LIVE_KEY1_GRID_H - 1);
        let wy = fy - gy0 as f64;
        for x in 0..width {
            let fx = ((x as f64 + 0.5) / width as f64) * (APPLE_LIVE_KEY1_GRID_W - 1) as f64;
            let gx0 = (fx.floor() as usize).min(APPLE_LIVE_KEY1_GRID_W - 1);
            let gx1 = (gx0 + 1).min(APPLE_LIVE_KEY1_GRID_W - 1);
            let wx = fx - gx0 as f64;

            let base = (y * width + x) * 3;
            let basis = [
                1.0_f64,
                f64::from(styled_rgb[base]),
                f64::from(styled_rgb[base + 1]),
                f64::from(styled_rgb[base + 2]),
            ];
            let pw = live_plane_weights(basis[1], basis[2], basis[3]);
            let spatial = [
                (gy0 * APPLE_LIVE_KEY1_GRID_W + gx0, (1.0 - wx) * (1.0 - wy)),
                (gy0 * APPLE_LIVE_KEY1_GRID_W + gx1, wx * (1.0 - wy)),
                (gy1 * APPLE_LIVE_KEY1_GRID_W + gx0, (1.0 - wx) * wy),
                (gy1 * APPLE_LIVE_KEY1_GRID_W + gx1, wx * wy),
            ];
            let mut rgb = [0.0_f64; 3];
            for (cell, sw) in spatial {
                if sw <= 0.0 {
                    continue;
                }
                let cell_off = cell * stride_cell;
                for (plane, &pw_k) in pw.iter().enumerate() {
                    let w = sw * pw_k;
                    if w <= 0.0 {
                        continue;
                    }
                    let p_off = cell_off + plane * stride_plane;
                    for (ch, out_ch) in rgb.iter_mut().enumerate() {
                        let c_off = p_off + ch * APPLE_LIVE_KEY1_TERMS;
                        let val = coeffs[c_off] * basis[0]
                            + coeffs[c_off + 1] * basis[1]
                            + coeffs[c_off + 2] * basis[2]
                            + coeffs[c_off + 3] * basis[3];
                        *out_ch += w * val;
                    }
                }
            }
            out.push(rgb[0] as f32);
            out.push(rgb[1] as f32);
            out.push(rgb[2] as f32);
        }
    }
    Ok(out)
}

/// Learn a Mode B per-frame `4×3×4×4×3` FP16 video reverse Key 1 model mapping
/// `styled_rgb -> unstyled_rgb`, quantize all 576 coefficients to IEEE-754
/// `f16`, evaluate the quantized Key 1 forward pass, and compute the exact
/// compensating `StyleDeltaMap` residual (P5).
pub fn apple_live_learn_reverse_key1_and_delta(
    styled_rgb: &[f32],
    unstyled_rgb: &[f32],
    width: usize,
    height: usize,
) -> Result<AppleLiveReverseStyleFrame, AppleStyleDataError> {
    let expected = width
        .checked_mul(height)
        .and_then(|p| p.checked_mul(3))
        .ok_or(AppleStyleDataError::InvalidRasterPair)?;
    if expected == 0 || styled_rgb.len() != expected || unstyled_rgb.len() != expected {
        return Err(AppleStyleDataError::InvalidRasterPair);
    }

    const CELLS: usize = APPLE_LIVE_KEY1_GRID_W * APPLE_LIVE_KEY1_GRID_H;
    const SLOTS: usize = CELLS * APPLE_LIVE_KEY1_PLANES;
    let mut xtx = vec![[[0.0_f64; 4]; 4]; SLOTS];
    let mut xty = vec![[[0.0_f64; 4]; 3]; SLOTS];

    for y in 0..height {
        let fy = ((y as f64 + 0.5) / height as f64) * (APPLE_LIVE_KEY1_GRID_H - 1) as f64;
        let gy0 = (fy.floor() as usize).min(APPLE_LIVE_KEY1_GRID_H - 1);
        let gy1 = (gy0 + 1).min(APPLE_LIVE_KEY1_GRID_H - 1);
        let wy = fy - gy0 as f64;
        for x in 0..width {
            let fx = ((x as f64 + 0.5) / width as f64) * (APPLE_LIVE_KEY1_GRID_W - 1) as f64;
            let gx0 = (fx.floor() as usize).min(APPLE_LIVE_KEY1_GRID_W - 1);
            let gx1 = (gx0 + 1).min(APPLE_LIVE_KEY1_GRID_W - 1);
            let wx = fx - gx0 as f64;

            let base = (y * width + x) * 3;
            let s = [
                f64::from(styled_rgb[base]),
                f64::from(styled_rgb[base + 1]),
                f64::from(styled_rgb[base + 2]),
            ];
            let u = [
                f64::from(unstyled_rgb[base]),
                f64::from(unstyled_rgb[base + 1]),
                f64::from(unstyled_rgb[base + 2]),
            ];
            if s.iter().any(|v| !v.is_finite()) || u.iter().any(|v| !v.is_finite()) {
                return Err(AppleStyleDataError::InvalidRasterPair);
            }
            let basis = [1.0, s[0], s[1], s[2]];
            let pw = live_plane_weights(s[0], s[1], s[2]);
            let spatial = [
                (gy0 * APPLE_LIVE_KEY1_GRID_W + gx0, (1.0 - wx) * (1.0 - wy)),
                (gy0 * APPLE_LIVE_KEY1_GRID_W + gx1, wx * (1.0 - wy)),
                (gy1 * APPLE_LIVE_KEY1_GRID_W + gx0, (1.0 - wx) * wy),
                (gy1 * APPLE_LIVE_KEY1_GRID_W + gx1, wx * wy),
            ];
            for (cell, sw) in spatial {
                if sw <= 0.0 {
                    continue;
                }
                for (plane, &pw_k) in pw.iter().enumerate() {
                    let w = sw * pw_k;
                    if w <= 1e-9 {
                        continue;
                    }
                    let slot = cell * APPLE_LIVE_KEY1_PLANES + plane;
                    let a = &mut xtx[slot];
                    for r in 0..4 {
                        for c in 0..4 {
                            a[r][c] += w * basis[r] * basis[c];
                        }
                    }
                    let b = &mut xty[slot];
                    for ch in 0..3 {
                        for r in 0..4 {
                            b[ch][r] += w * basis[r] * u[ch];
                        }
                    }
                }
            }
        }
    }

    // Solve regularized ridge regression toward identity `[0, 1, 0, 0]` / `[0, 0, 1, 0]` / `[0, 0, 0, 1]`
    // and quantize immediately to IEEE-754 f16.
    let ridge = 1e-2_f64;
    let mut key1_bytes = Vec::with_capacity(APPLE_LIVE_KEY1_BYTE_COUNT);
    for slot in 0..SLOTS {
        let mut a = xtx[slot];
        for (diag, row) in a.iter_mut().enumerate() {
            row[diag] += ridge;
        }
        for ch in 0..3 {
            let mut rhs = xty[slot][ch];
            // Identity prior: term (ch + 1) = 1.0
            rhs[ch + 1] += ridge;
            let solved = solve_4x4(a, rhs).unwrap_or_else(|| {
                let mut id = [0.0_f64; 4];
                id[ch + 1] = 1.0;
                id
            });
            for &val in &solved {
                let q = f16::from_f32((val as f32).clamp(-4.0, 4.0));
                key1_bytes.extend_from_slice(&q.to_le_bytes());
            }
        }
    }

    // Evaluate forward reversal using the ACTUAL quantized FP16 Key 1, then compute residual DeltaMap.
    let predicted = apple_live_eval_reverse_key1(styled_rgb, width, height, &key1_bytes)?;
    let mut delta_rgb_f32 = Vec::with_capacity(expected);
    let mut delta_rgb16 = Vec::with_capacity(expected);
    let mut styled_sq = 0.0_f64;
    let mut key1_sq = 0.0_f64;
    let mut replay_sq = 0.0_f64;
    let inv_span = 1.0_f32 / (2.0 * APPLE_LIVE_DELTA_LINEAR_RANGE);
    for i in 0..expected {
        let u = unstyled_rgb[i];
        let s = styled_rgb[i];
        let p = predicted[i];
        let residual = u - p;
        delta_rgb_f32.push(residual);
        let norm = (0.5 + residual * inv_span).clamp(0.0, 1.0);
        let code = (norm * 65_535.0).round() as u16;
        delta_rgb16.push(code);
        let decoded_delta =
            (f32::from(code) / 65_535.0 - 0.5) * (2.0 * APPLE_LIVE_DELTA_LINEAR_RANGE);
        let replayed = p + decoded_delta;
        styled_sq += f64::from(s - u).powi(2);
        key1_sq += f64::from(p - u).powi(2);
        replay_sq += f64::from(replayed - u).powi(2);
    }

    let n_vals = expected as f64;
    Ok(AppleLiveReverseStyleFrame {
        key1_bytes,
        delta_rgb_f32,
        delta_rgb16,
        styled_rmse: (styled_sq / n_vals).sqrt(),
        key1_only_rmse: (key1_sq / n_vals).sqrt(),
        full_replay_rmse: (replay_sq / n_vals).sqrt(),
    })
}

/// Build a Mode B (`bypassed = 0`) per-frame `smartstyle-info` binary plist
/// including the learned 1,152-byte FP16 Key 1 alongside GTC (Key 3), Key 4,
/// Key 5, and Key `h` (P5).
pub fn apple_live_non_bypass_frame_style(
    scene_rgb: &[f32],
    rendered_unstyled_rgb: &[f32],
    storage_exposure: f32,
    base_gain: f32,
    key1_bytes: Vec<u8>,
    prev_curve: Option<&[f64; 256]>,
) -> Result<(AppleLiveFrameStyle, [f64; 256]), AppleStyleDataError> {
    if key1_bytes.len() != APPLE_LIVE_KEY1_BYTE_COUNT {
        return Err(AppleStyleDataError::InvalidLength {
            actual: key1_bytes.len(),
            expected: APPLE_LIVE_KEY1_BYTE_COUNT,
        });
    }
    let thumb_exposure = (storage_exposure * base_gain).max(1e-3);
    let apple_log_codes = apple_style_linear_thumbnail_codes(scene_rgb, thumb_exposure)?;
    let gtc = fit_live_constrained_global_tone_curve(
        scene_rgb,
        rendered_unstyled_rgb,
        storage_exposure,
        prev_curve,
        None,
        true,
    )?;
    let metadata = serialize_binary_plist(PlistValue::Dictionary(BTreeMap::from([
        ("0".into(), PlistValue::Integer(16)),
        ("1".into(), PlistValue::Data(key1_bytes.clone())),
        ("2".into(), PlistValue::Bool(true)),
        ("3".into(), PlistValue::Data(gtc.data)),
        ("4".into(), PlistValue::Real(f64::from(storage_exposure))),
        ("5".into(), PlistValue::Integer(2)),
        ("h".into(), PlistValue::Real(f64::from(base_gain))),
    ])))?;
    Ok((
        AppleLiveFrameStyle {
            apple_log_codes,
            metadata,
            storage_exposure,
            base_gain,
            key1_bytes: Some(key1_bytes),
        },
        gtc.linear_nodes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_binary_plist;

    fn sample_rgb(w: usize, h: usize, scale: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                out.push((0.08 + 0.75 * fx) * scale);
                out.push((0.06 + 0.65 * fy) * scale);
                out.push((0.05 + 0.55 * (1.0 - fx * 0.5)) * scale);
            }
        }
        out
    }

    #[test]
    fn p3_exposure_and_constrained_gtc_decouple_key4_and_h_with_distinct_terminal_node() {
        let rendered = vec![sample_rgb(32, 24, 1.0); 4];
        let mut scene = vec![sample_rgb(32, 24, 2.2); 4];
        // Inject a single 25x specular spike in frame 1 to prove robust exposure resists collapse.
        scene[1][0] = 25.0;
        let styles = apple_live_clip_styles(&scene, &rendered, None, Some(0)).unwrap();
        assert_eq!(styles.len(), 4);
        assert!(
            styles[1].storage_exposure < 8.0,
            "single specular should not blow up key4"
        );
        assert!(styles[0].base_gain > 0.45 && styles[0].base_gain < 1.0);
        let PlistValue::Dictionary(dict) = parse_binary_plist(&styles[0].metadata).unwrap() else {
            panic!("expected plist dict");
        };
        assert_eq!(dict.get("0"), Some(&PlistValue::Integer(16)));
        assert_eq!(dict.get("5"), Some(&PlistValue::Integer(2)));
        let Some(PlistValue::Data(gtc)) = dict.get("3") else {
            panic!("expected key 3 data");
        };
        assert_eq!(gtc.len(), 516);
        let prev = u16::from_le_bytes([gtc[512], gtc[513]]);
        let last = u16::from_le_bytes([gtc[514], gtc[515]]);
        assert!(last >= prev);
    }

    #[test]
    fn p4_dynamic_texture_metadata_records_faces_and_preserves_empty_scenes() {
        let empty = apple_live_texture_metadata_for_frame(&[]).unwrap();
        let PlistValue::Dictionary(d0) = parse_binary_plist(&empty).unwrap() else {
            panic!("expected dict");
        };
        assert_eq!(
            d0.get("TextureStyleFaceAttitudeMetadata"),
            Some(&PlistValue::Array(vec![]))
        );

        let with_face = apple_live_texture_metadata_for_frame(&[AppleLiveFaceAttitude {
            bbox_xywh: [0.3, 0.2, 0.25, 0.3],
            confidence: 0.98,
            pitch_deg: -5.5,
            yaw_deg: 12.25,
            roll_deg: 1.5,
        }])
        .unwrap();
        let PlistValue::Dictionary(d1) = parse_binary_plist(&with_face).unwrap() else {
            panic!("expected dict");
        };
        let Some(PlistValue::Array(arr)) = d1.get("TextureStyleFaceAttitudeMetadata") else {
            panic!("expected face array");
        };
        assert_eq!(arr.len(), 1);
    }

    #[test]
    fn p5_mode_b_reverse_key1_and_delta_achieve_near_zero_replay_error() {
        let (w, h) = (32, 24);
        let unstyled = sample_rgb(w, h, 1.0);
        let styled = apple_live_apply_portable_style(
            &unstyled,
            w,
            h,
            AppleLiveStyleApplyParams {
                cast: AppleLiveStyleCast::Amber,
                tone: -0.35,
                color: 0.25,
                intensity: 1.0,
            },
        )
        .unwrap();
        let learned = apple_live_learn_reverse_key1_and_delta(&styled, &unstyled, w, h).unwrap();
        assert_eq!(learned.key1_bytes.len(), APPLE_LIVE_KEY1_BYTE_COUNT);
        assert!(
            learned.styled_rmse > 0.02,
            "style should measurably alter pixels: {}",
            learned.styled_rmse
        );
        assert!(
            learned.key1_only_rmse < learned.styled_rmse * 0.25,
            "quantized Key 1 should invert most of the style ({} vs {})",
            learned.key1_only_rmse,
            learned.styled_rmse
        );
        assert!(
            learned.full_replay_rmse < 5e-4,
            "quantized Key 1 + Delta should achieve near-zero replay error ({})",
            learned.full_replay_rmse
        );
    }
}
