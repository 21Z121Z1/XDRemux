//! Live Photo Styles temporal matte stabilization (P1) and joint still+video
//! low-frequency scene-linear reference reconstruction (P2).
//!
//! Both stages operate purely on caller-supplied linear video observations,
//! optional still HDR/SDR anchor luminances, and semantic masks. They never
//! invent Apple camera metadata or hallucinate absent people/sky masks.

use crate::de_ltm::video::{register_video_luma, GlobalMotion};
use crate::de_ltm::{positive_luminance, sample_bilinear, AreaReduction};
use crate::{HdrError, LinearPixel, Result};

const LIVE_SCENE_GRID_W: usize = 16;
const LIVE_SCENE_GRID_H: usize = 12;
const STILL_REGISTRATION_MIN_CORRELATION: f64 = 0.50;
const EMPTY_MATTE_PEAK_THRESHOLD: u8 = 8;
const EMPTY_MATTE_ACTIVE_FRACTION: f64 = 0.0005;
const LUMA_EPS: f32 = 1e-5;

fn invalid(detail: impl Into<String>) -> HdrError {
    HdrError::invalid("live styles scene", detail)
}

/// Pairwise frame-to-frame global similarity transforms (`frame[t] -> frame[t-1]`)
/// and cumulative transforms (`frame[t] -> frame[0]`) computed from video luma.
#[derive(Debug, Clone)]
pub struct LiveVideoMotionChain {
    /// Transform mapping normalized coordinates in frame `t` to frame `t - 1`.
    /// `step_to_prev[0]` is `GlobalMotion::IDENTITY`.
    pub step_to_prev: Vec<GlobalMotion>,
    /// Pairwise registration correlations (`step_correlation[0] == 1.0`).
    pub step_correlation: Vec<f64>,
}

impl LiveVideoMotionChain {
    /// Estimate global similarity motion between consecutive frames from their
    /// linear luminance rasters (`width * height` pixels each).
    pub fn estimate(luma_frames: &[Vec<[f32; 1]>], size: (usize, usize)) -> Result<Self> {
        let (w, h) = size;
        if luma_frames.is_empty() || w < 4 || h < 4 {
            return Err(invalid("motion chain requires non-empty frames >= 4x4"));
        }
        let expected = w
            .checked_mul(h)
            .ok_or_else(|| invalid("frame size overflow"))?;
        for frame in luma_frames {
            if frame.len() != expected {
                return Err(invalid("frame luma size mismatch"));
            }
        }
        let mut step_to_prev = Vec::with_capacity(luma_frames.len());
        let mut step_correlation = Vec::with_capacity(luma_frames.len());
        step_to_prev.push(GlobalMotion::IDENTITY);
        step_correlation.push(1.0);
        for t in 1..luma_frames.len() {
            match register_video_luma(&luma_frames[t - 1], &luma_frames[t], size) {
                Ok(fit) if fit.correlation.is_finite() && fit.correlation >= 0.25 => {
                    // register_video_luma returns transform mapping target (frame t) -> source (frame t-1)
                    step_to_prev.push(fit.transform);
                    step_correlation.push(fit.correlation);
                }
                _ => {
                    step_to_prev.push(GlobalMotion::IDENTITY);
                    step_correlation.push(0.0);
                }
            }
        }
        Ok(Self {
            step_to_prev,
            step_correlation,
        })
    }
}

/// Compute Rec.2020 linear luminance (`[f32; 1]`) from interleaved RGB (`f32` triplets).
pub fn linear_rec2020_luminance(rgb: &[f32]) -> Result<Vec<[f32; 1]>> {
    if rgb.is_empty() || !rgb.len().is_multiple_of(3) {
        return Err(invalid(
            "interleaved RGB buffer length must be a non-empty multiple of 3",
        ));
    }
    let mut out = Vec::with_capacity(rgb.len() / 3);
    for px in rgb.as_chunks::<3>().0 {
        if !px.iter().all(|v| v.is_finite()) {
            return Err(invalid("non-finite RGB pixel in video observation"));
        }
        let y = (0.2627 * px[0] + 0.6780 * px[1] + 0.0593 * px[2]).max(LUMA_EPS);
        out.push([y]);
    }
    Ok(out)
}

/// Compute Display P3 linear luminance from `LinearPixel` (`[f32; 4]`) buffer.
pub fn display_p3_luma_plane(pixels: &[LinearPixel]) -> Vec<[f32; 1]> {
    pixels.iter().map(|px| [positive_luminance(px)]).collect()
}

fn box_mean_scalar(input: &[f32], (w, h): (usize, usize), radius: usize) -> Vec<f32> {
    if radius == 0 || w == 0 || h == 0 {
        return input.to_vec();
    }
    let mut horiz = vec![0.0_f32; input.len()];
    for y in 0..h {
        let row = &input[y * w..(y + 1) * w];
        let dst = &mut horiz[y * w..(y + 1) * w];
        let mut sum: f32 = row.iter().take(radius.min(w - 1) + 1).copied().sum();
        for x in 0..w {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(w - 1);
            dst[x] = sum / (right - left + 1) as f32;
            if x >= radius {
                sum -= row[x - radius];
            }
            if x + radius + 1 < w {
                sum += row[x + radius + 1];
            }
        }
    }
    let mut out = vec![0.0_f32; input.len()];
    let mut cols = vec![0.0_f32; w];
    for y in 0..=radius.min(h - 1) {
        for x in 0..w {
            cols[x] += horiz[y * w + x];
        }
    }
    for y in 0..h {
        let top = y.saturating_sub(radius);
        let bottom = (y + radius).min(h - 1);
        let denom = (bottom - top + 1) as f32;
        for x in 0..w {
            out[y * w + x] = cols[x] / denom;
            if y >= radius {
                cols[x] -= horiz[(y - radius) * w + x];
            }
            if y + radius + 1 < h {
                cols[x] += horiz[(y + radius + 1) * w + x];
            }
        }
    }
    out
}

/// Fast single-channel guided filter (`guide` and `src` in `[0, 1]`) for crisp
/// edge-aligned matte refinement without foreground/background bleeding.
fn guided_filter_luma(
    guide: &[f32],
    src: &[f32],
    size: (usize, usize),
    radius: usize,
    eps: f32,
) -> Vec<f32> {
    let mean_i = box_mean_scalar(guide, size, radius);
    let mean_p = box_mean_scalar(src, size, radius);
    let ii: Vec<f32> = guide.iter().map(|&v| v * v).collect();
    let ip: Vec<f32> = guide.iter().zip(src).map(|(&g, &p)| g * p).collect();
    let mean_ii = box_mean_scalar(&ii, size, radius);
    let mean_ip = box_mean_scalar(&ip, size, radius);

    let mut a = vec![0.0_f32; guide.len()];
    let mut b = vec![0.0_f32; guide.len()];
    for idx in 0..guide.len() {
        let var_i = (mean_ii[idx] - mean_i[idx] * mean_i[idx]).max(0.0);
        let cov_ip = mean_ip[idx] - mean_i[idx] * mean_p[idx];
        let slope = cov_ip / (var_i + eps);
        a[idx] = slope;
        b[idx] = mean_p[idx] - slope * mean_i[idx];
    }
    let mean_a = box_mean_scalar(&a, size, radius);
    let mean_b = box_mean_scalar(&b, size, radius);
    guide
        .iter()
        .enumerate()
        .map(|(idx, &g)| (mean_a[idx] * g + mean_b[idx]).clamp(0.0, 1.0))
        .collect()
}

fn is_genuinely_empty_matte(matte: &[u8]) -> bool {
    if matte.is_empty() {
        return true;
    }
    let mut peak = 0_u8;
    let mut active = 0_usize;
    for &v in matte {
        if v > peak {
            peak = v;
        }
        if v >= EMPTY_MATTE_PEAK_THRESHOLD {
            active += 1;
        }
    }
    peak < EMPTY_MATTE_PEAK_THRESHOLD
        || (active as f64 / matte.len() as f64) < EMPTY_MATTE_ACTIVE_FRACTION
}

fn sample_scalar_bilinear(plane: &[f32], (w, h): (usize, usize), nx: f64, ny: f64) -> Option<f32> {
    if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
        return None;
    }
    let px = (nx * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
    let py = (ny * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
    let x0 = px.floor() as usize;
    let y0 = py.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = (px - x0 as f64) as f32;
    let fy = (py - y0 as f64) as f32;
    let v00 = plane[y0 * w + x0];
    let v10 = plane[y0 * w + x1];
    let v01 = plane[y1 * w + x0];
    let v11 = plane[y1 * w + x1];
    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    Some(top + (bot - top) * fy)
}

/// Stabilize a sequence of per-frame semantic mattes (`L8`, `matte_size`) using
/// motion-compensated bidirectional temporal smoothing with appearance-based
/// occlusion gating and luma-guided edge refinement (P1).
///
/// Frames whose raw semantic observation is empty stay genuinely empty (no
/// synthetic foreground/sky hallucination).
pub fn stabilize_live_matte_sequence(
    raw_mattes: &[Vec<u8>],
    matte_size: (usize, usize),
    video_luma: &[Vec<[f32; 1]>],
    luma_size: (usize, usize),
    motion: &LiveVideoMotionChain,
) -> Result<Vec<Vec<u8>>> {
    let n = raw_mattes.len();
    let (mw, mh) = matte_size;
    if n == 0 || n != video_luma.len() || n != motion.step_to_prev.len() || mw < 2 || mh < 2 {
        return Err(invalid("inconsistent matte sequence inputs"));
    }
    let mpixels = mw
        .checked_mul(mh)
        .ok_or_else(|| invalid("matte dimension overflow"))?;
    for m in raw_mattes {
        if m.len() != mpixels {
            return Err(invalid("matte frame byte length mismatch"));
        }
    }

    // Build per-frame normalized log-luma guide at matte resolution for occlusion
    // gating and guided edge refinement.
    let mut guides: Vec<Vec<f32>> = Vec::with_capacity(n);
    let mut log_guides: Vec<Vec<f32>> = Vec::with_capacity(n);
    for luma in video_luma {
        let mut g = Vec::with_capacity(mpixels);
        let mut lg = Vec::with_capacity(mpixels);
        for y in 0..mh {
            let ny = (y as f64 + 0.5) / mh as f64;
            for x in 0..mw {
                let nx = (x as f64 + 0.5) / mw as f64;
                let lum = sample_bilinear(
                    luma,
                    luma_size,
                    nx * luma_size.0 as f64 - 0.5,
                    ny * luma_size.1 as f64 - 0.5,
                )[0]
                .max(LUMA_EPS);
                let l2 = lum.log2();
                lg.push(l2);
                // Map [-8, +4] log2 luminance into [0, 1] for guided edge alignment.
                g.push(((l2 + 8.0) / 12.0).clamp(0.0, 1.0));
            }
        }
        guides.push(g);
        log_guides.push(lg);
    }

    let empty_flags: Vec<bool> = raw_mattes
        .iter()
        .map(|m| is_genuinely_empty_matte(m))
        .collect();
    if empty_flags.iter().all(|&e| e) {
        return Ok(vec![vec![0_u8; mpixels]; n]);
    }

    let raw_f32: Vec<Vec<f32>> = raw_mattes
        .iter()
        .map(|m| m.iter().map(|&v| f32::from(v) / 255.0).collect())
        .collect();

    // Forward pass: warp frame t-1 into frame t with occlusion gating.
    let mut forward = vec![vec![0.0_f32; mpixels]; n];
    forward[0] = raw_f32[0].clone();
    for t in 1..n {
        if empty_flags[t] {
            continue;
        }
        let corr = motion.step_correlation[t];
        let base_alpha = if corr >= 0.40 { 0.45_f32 } else { 0.15_f32 };
        let tf = motion.step_to_prev[t];
        let (left, right) = forward.split_at_mut(t);
        let prev_m = &left[t - 1];
        let prev_l = &log_guides[t - 1];
        let curr_m = &raw_f32[t];
        let curr_l = &log_guides[t];
        let dst = &mut right[0];
        for y in 0..mh {
            let ny = (y as f64 + 0.5) / mh as f64;
            for x in 0..mw {
                let idx = y * mw + x;
                let nx = (x as f64 + 0.5) / mw as f64;
                let (px, py) = tf.apply(nx, ny);
                let mut blended = curr_m[idx];
                if let (Some(warped_m), Some(warped_l)) = (
                    sample_scalar_bilinear(prev_m, matte_size, px, py),
                    sample_scalar_bilinear(prev_l, matte_size, px, py),
                ) {
                    let luma_diff = (curr_l[idx] - warped_l).abs();
                    let matte_diff = (curr_m[idx] - warped_m).abs();
                    // Occlusion & new-object gate: drop temporal weight sharply on
                    // large appearance changes (> 0.40 EV) or large mask jumps.
                    let occ_gate = (-luma_diff * luma_diff / (2.0 * 0.35 * 0.35)).exp()
                        * (-matte_diff * matte_diff / (2.0 * 0.45 * 0.45)).exp();
                    let w_prev = base_alpha * occ_gate;
                    blended = (1.0 - w_prev) * curr_m[idx] + w_prev * warped_m;
                }
                dst[idx] = blended;
            }
        }
    }

    // Backward pass: warp frame t+1 into frame t and combine symmetrically so
    // temporal stabilization has zero causal lag.
    let mut backward = vec![vec![0.0_f32; mpixels]; n];
    backward[n - 1] = raw_f32[n - 1].clone();
    for t in (0..n - 1).rev() {
        if empty_flags[t] {
            continue;
        }
        let corr = motion.step_correlation[t + 1];
        let base_alpha = if corr >= 0.40 { 0.45_f32 } else { 0.15_f32 };
        // Inverse of (t+1 -> t) maps t -> t+1.
        let tf_inv = motion.step_to_prev[t + 1].inverse();
        let (left, right) = backward.split_at_mut(t + 1);
        let next_m = &right[0];
        let next_l = &log_guides[t + 1];
        let curr_m = &raw_f32[t];
        let curr_l = &log_guides[t];
        let dst = &mut left[t];
        for y in 0..mh {
            let ny = (y as f64 + 0.5) / mh as f64;
            for x in 0..mw {
                let idx = y * mw + x;
                let nx = (x as f64 + 0.5) / mw as f64;
                let (nx_next, ny_next) = tf_inv.apply(nx, ny);
                let mut blended = curr_m[idx];
                if let (Some(warped_m), Some(warped_l)) = (
                    sample_scalar_bilinear(next_m, matte_size, nx_next, ny_next),
                    sample_scalar_bilinear(next_l, matte_size, nx_next, ny_next),
                ) {
                    let luma_diff = (curr_l[idx] - warped_l).abs();
                    let matte_diff = (curr_m[idx] - warped_m).abs();
                    let occ_gate = (-luma_diff * luma_diff / (2.0 * 0.35 * 0.35)).exp()
                        * (-matte_diff * matte_diff / (2.0 * 0.45 * 0.45)).exp();
                    let w_next = base_alpha * occ_gate;
                    blended = (1.0 - w_next) * curr_m[idx] + w_next * warped_m;
                }
                dst[idx] = blended;
            }
        }
    }

    // Merge forward + backward + edge-aware guided refinement.
    let mut output = Vec::with_capacity(n);
    for t in 0..n {
        if empty_flags[t] {
            output.push(vec![0_u8; mpixels]);
            continue;
        }
        let merged: Vec<f32> = forward[t]
            .iter()
            .zip(&backward[t])
            .map(|(&f, &b)| 0.5 * (f + b))
            .collect();
        let refined = guided_filter_luma(&guides[t], &merged, matte_size, 1, 0.01);
        // Blend lightly with unguided merged mask so interior matte opacity never
        // washes out on flat regions while edges stay crisp.
        let quantized: Vec<u8> = merged
            .iter()
            .zip(&refined)
            .map(|(&m, &r)| ((0.65 * m + 0.35 * r).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        output.push(quantized);
    }
    Ok(output)
}

/// Still-photo HDR anchor supplying calibrated scene-vs-SDR low-frequency gain
/// at the Live Photo's `still-image-time` frame.
#[derive(Debug, Clone)]
pub struct LiveStillSceneAnchor<'a> {
    /// Still cover SDR linear luminance raster (`still_size`).
    pub sdr_luma: &'a [[f32; 1]],
    /// Still cover reconstructed HDR linear luminance raster (`still_size`).
    pub hdr_luma: &'a [[f32; 1]],
    pub still_size: (usize, usize),
    /// Index of the video frame closest to `still-image-time`.
    pub still_frame_index: usize,
}

/// Optional semantic masks at video thumbnail resolution used to keep
/// low-frequency scene correction smooth within sky/person/skin regions.
#[derive(Debug, Clone, Default)]
pub struct LiveFrameSemanticGuides<'a> {
    pub person: Option<&'a [u8]>,
    pub skin: Option<&'a [u8]>,
    pub sky: Option<&'a [u8]>,
    pub size: (usize, usize),
}

#[derive(Debug, Clone)]
pub struct LiveSceneReconstruction {
    /// Reconstructed per-frame scene-linear Rec.2020 interleaved RGB (`width * height * 3`).
    pub scene_rgb_frames: Vec<Vec<f32>>,
    /// True when the still cover HDR anchor passed geometric registration (`corr >= 0.5`).
    pub still_anchor_used: bool,
    /// Geometric registration correlation between still SDR and video still-frame (`None` if no still anchor).
    pub still_registration_correlation: Option<f64>,
    /// Measured median log2 headroom ratio `log2(HDR / SDR)` at the still anchor, in EV.
    pub still_anchor_median_boost_ev: f64,
    /// Per-frame estimated highlight expansion peak (linear multiplier).
    pub frame_peak_boost: Vec<f32>,
}

/// Downsample `[[f32; 1]]` via exact area reduction when source is larger than target.
fn resample_luma(
    src: &[[f32; 1]],
    src_size: (usize, usize),
    dst_size: (usize, usize),
) -> Result<Vec<[f32; 1]>> {
    if src_size == dst_size {
        return Ok(src.to_vec());
    }
    if src_size.0 >= dst_size.0 && src_size.1 >= dst_size.1 {
        let mut reducer = AreaReduction::<1>::new(src_size, dst_size)?;
        for row in src.chunks_exact(src_size.0) {
            reducer.push_row(row)?;
        }
        return reducer.finish();
    }
    let mut out = Vec::with_capacity(dst_size.0 * dst_size.1);
    for y in 0..dst_size.1 {
        let ny = (y as f64 + 0.5) / dst_size.1 as f64;
        for x in 0..dst_size.0 {
            let nx = (x as f64 + 0.5) / dst_size.0 as f64;
            out.push(sample_bilinear(
                src,
                src_size,
                nx * src_size.0 as f64 - 0.5,
                ny * src_size.1 as f64 - 0.5,
            ));
        }
    }
    Ok(out)
}

/// Fit a smooth 16x12 low-frequency log2-luminance correction field from
/// weighted per-pixel observations `(delta_ev, weight)`.
fn fit_lowfreq_delta_grid(
    obs_delta: &[f32],
    obs_weight: &[f32],
    size: (usize, usize),
    semantic: Option<&LiveFrameSemanticGuides<'_>>,
) -> Vec<f32> {
    let (w, h) = size;
    let gw = LIVE_SCENE_GRID_W;
    let gh = LIVE_SCENE_GRID_H;
    let mut sum = vec![0.0_f64; gw * gh];
    let mut wsum = vec![0.0_f64; gw * gh];
    let mut sky_vote = vec![0.0_f64; gw * gh];
    let mut person_vote = vec![0.0_f64; gw * gh];

    for y in 0..h {
        let gy = ((y * gh) / h).min(gh - 1);
        for x in 0..w {
            let gx = ((x * gw) / w).min(gw - 1);
            let idx = y * w + x;
            let cell = gy * gw + gx;
            let wt = f64::from(obs_weight[idx]);
            if wt > 0.0 {
                sum[cell] += f64::from(obs_delta[idx]) * wt;
                wsum[cell] += wt;
            }
            if let Some(sem) = semantic {
                let (sw, sh) = sem.size;
                if sw > 0 && sh > 0 {
                    let sx = (x * sw / w).min(sw - 1);
                    let sy = (y * sh / h).min(sh - 1);
                    let sidx = sy * sw + sx;
                    if let Some(sky) = sem.sky {
                        if sky.get(sidx).copied().unwrap_or(0) > 127 {
                            sky_vote[cell] += 1.0;
                        }
                    }
                    if let Some(person) = sem.person {
                        if person.get(sidx).copied().unwrap_or(0) > 127 {
                            person_vote[cell] += 1.0;
                        }
                    }
                }
            }
        }
    }

    let total_w: f64 = wsum.iter().sum();
    let global_mean = if total_w > 1e-6 {
        sum.iter().sum::<f64>() / total_w
    } else {
        0.0
    };
    let mut grid: Vec<f64> = (0..gw * gh)
        .map(|c| {
            if wsum[c] > 1e-6 {
                sum[c] / wsum[c]
            } else {
                global_mean
            }
        })
        .collect();

    // Region-aware Laplacian diffusion (12 iterations): strongly smooths within
    // same semantic class (sky/person/background) and gently across boundaries
    // to prevent halos between bright sky and foreground subjects.
    let cell_pixels = ((w * h) / (gw * gh)).max(1) as f64;
    let is_sky: Vec<bool> = sky_vote.iter().map(|&v| v > 0.4 * cell_pixels).collect();
    let is_person: Vec<bool> = person_vote.iter().map(|&v| v > 0.4 * cell_pixels).collect();

    for _ in 0..12 {
        let prev = grid.clone();
        for gy in 0..gh {
            for gx in 0..gw {
                let c = gy * gw + gx;
                let data_w = (wsum[c] / cell_pixels).min(4.0);
                let data_val = if wsum[c] > 1e-6 {
                    sum[c] / wsum[c]
                } else {
                    global_mean
                };
                let mut acc = data_w * data_val;
                let mut norm = data_w;
                for (dx, dy) in [(-1_isize, 0_isize), (1, 0), (0, -1), (0, 1)] {
                    let nx = gx as isize + dx;
                    let ny = gy as isize + dy;
                    if nx >= 0 && nx < gw as isize && ny >= 0 && ny < gh as isize {
                        let nc = ny as usize * gw + nx as usize;
                        let same_region = is_sky[c] == is_sky[nc] && is_person[c] == is_person[nc];
                        let edge_w = if same_region { 0.85 } else { 0.15 };
                        acc += edge_w * prev[nc];
                        norm += edge_w;
                    }
                }
                grid[c] = (acc / norm.max(1e-6)).clamp(-1.5, 3.5);
            }
        }
    }
    grid.into_iter().map(|v| v as f32).collect()
}

/// Evaluate the 16x12 low-frequency correction grid at full thumbnail resolution.
fn eval_lowfreq_grid(grid: &[f32], size: (usize, usize)) -> Vec<f32> {
    let (w, h) = size;
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let ny = (y as f64 + 0.5) / h as f64;
        for x in 0..w {
            let nx = (x as f64 + 0.5) / w as f64;
            let v = sample_scalar_bilinear(grid, (LIVE_SCENE_GRID_W, LIVE_SCENE_GRID_H), nx, ny)
                .unwrap_or(0.0);
            out.push(v);
        }
    }
    out
}

/// Self-derived per-frame low-frequency log2 highlight-shoulder recovery proxy
/// used for occluded/newly-revealed regions or when no still HDR anchor passes
/// registration. Maps compressed display highlights smoothly back toward scene
/// linear without altering shadows or inventing gain below SDR midtones.
fn single_frame_lowfreq_delta_proxy(luma: &[[f32; 1]], size: (usize, usize)) -> Vec<f32> {
    let raw: Vec<f32> = luma
        .iter()
        .map(|&[y]| {
            // Smooth shoulder above y = 0.65 (recovers gentle vendor highlight
            // compression while remaining strictly 0 EV in shadows/midtones).
            if y <= 0.65 {
                0.0
            } else {
                let excess = (y - 0.65).min(4.0);
                (0.28 * (1.0 + excess).log2()).clamp(0.0, 1.0)
            }
        })
        .collect();
    let weights = vec![1.0_f32; raw.len()];
    let grid = fit_lowfreq_delta_grid(&raw, &weights, size, None);
    eval_lowfreq_grid(&grid, size)
}

/// Reconstruct scene-linear Rec.2020 RGB frames for a Live Photo video using
/// joint still-cover HDR calibration + low-frequency motion propagation +
/// current-frame high-frequency detail preservation (P2).
///
/// Implements: `log L_t^scene = log L_t^video + Delta_t^low`, keeping every
/// video frame's high-frequency texture, edges, and motion blur intact.
/// If `still_anchor` is absent or geometric registration correlation `< 0.5`,
/// explicitly falls back to temporally smoothed single-video estimation and
/// records `still_anchor_used = false`.
pub fn reconstruct_live_scene_sequence(
    video_rgb_frames: &[Vec<f32>],
    size: (usize, usize),
    still_anchor: Option<&LiveStillSceneAnchor<'_>>,
    semantic_guides: Option<&[LiveFrameSemanticGuides<'_>]>,
) -> Result<LiveSceneReconstruction> {
    LiveSceneAnalysis::new(video_rgb_frames, size)?.reconstruct(still_anchor, semantic_guides)
}

/// Luminance and registration shared by matte stabilization and scene reconstruction.
pub struct LiveSceneAnalysis<'a> {
    frames: &'a [Vec<f32>],
    size: (usize, usize),
    luma: Vec<Vec<[f32; 1]>>,
    motion: LiveVideoMotionChain,
}

impl<'a> LiveSceneAnalysis<'a> {
    pub fn new(frames: &'a [Vec<f32>], size: (usize, usize)) -> Result<Self> {
        let (w, h) = size;
        if frames.is_empty() || w < 4 || h < 4 {
            return Err(invalid(
                "scene reconstruction requires non-empty frames >= 4x4",
            ));
        }
        let expected_rgb = w
            .checked_mul(h)
            .and_then(|p| p.checked_mul(3))
            .ok_or_else(|| invalid("scene RGB dimension overflow"))?;
        let mut luma = Vec::with_capacity(frames.len());
        for frame in frames {
            if frame.len() != expected_rgb {
                return Err(invalid("video RGB frame size mismatch"));
            }
            luma.push(linear_rec2020_luminance(frame)?);
        }
        let motion = LiveVideoMotionChain::estimate(&luma, size)?;
        Ok(Self {
            frames,
            size,
            luma,
            motion,
        })
    }

    pub fn stabilize_matte(
        &self,
        raw_mattes: &[Vec<u8>],
        matte_size: (usize, usize),
    ) -> Result<Vec<Vec<u8>>> {
        stabilize_live_matte_sequence(raw_mattes, matte_size, &self.luma, self.size, &self.motion)
    }

    pub fn reconstruct(
        &self,
        still_anchor: Option<&LiveStillSceneAnchor<'_>>,
        semantic_guides: Option<&[LiveFrameSemanticGuides<'_>]>,
    ) -> Result<LiveSceneReconstruction> {
        reconstruct_analyzed_scene(self, still_anchor, semantic_guides)
    }
}

fn reconstruct_analyzed_scene(
    analysis: &LiveSceneAnalysis<'_>,
    still_anchor: Option<&LiveStillSceneAnchor<'_>>,
    semantic_guides: Option<&[LiveFrameSemanticGuides<'_>]>,
) -> Result<LiveSceneReconstruction> {
    let video_rgb_frames = analysis.frames;
    let size = analysis.size;
    let (w, h) = size;
    let n = video_rgb_frames.len();
    let video_luma = &analysis.luma;
    let motion = &analysis.motion;
    let log_luma: Vec<Vec<f32>> = video_luma
        .iter()
        .map(|frame| frame.iter().map(|&[y]| y.max(LUMA_EPS).log2()).collect())
        .collect();

    // Per-frame own low-frequency fallback estimate.
    let self_deltas: Vec<Vec<f32>> = video_luma
        .iter()
        .map(|luma| single_frame_lowfreq_delta_proxy(luma, size))
        .collect();

    // Attempt still-cover HDR registration at still_frame_index.
    let mut still_anchor_used = false;
    let mut still_corr: Option<f64> = None;
    let mut still_median_boost_ev = 0.0_f64;
    let mut anchor_idx = 0usize;
    let mut anchor_delta_field: Option<Vec<f32>> = None;

    if let Some(anchor) = still_anchor {
        let idx = anchor.still_frame_index.min(n - 1);
        anchor_idx = idx;
        if anchor.still_size.0 >= 4
            && anchor.still_size.1 >= 4
            && anchor.sdr_luma.len() == anchor.still_size.0 * anchor.still_size.1
            && anchor.hdr_luma.len() == anchor.sdr_luma.len()
        {
            let still_sdr_scaled = resample_luma(anchor.sdr_luma, anchor.still_size, size)?;
            if let Ok(fit) = register_video_luma(&still_sdr_scaled, &video_luma[idx], size) {
                still_corr = Some(fit.correlation);
                if fit.correlation.is_finite()
                    && fit.correlation >= STILL_REGISTRATION_MIN_CORRELATION
                {
                    let mut obs_delta = vec![0.0_f32; w * h];
                    let mut obs_weight = vec![0.0_f32; w * h];
                    let mut valid_boosts = Vec::new();
                    for y in 0..h {
                        let ny = (y as f64 + 0.5) / h as f64;
                        for x in 0..w {
                            let nx = (x as f64 + 0.5) / w as f64;
                            let (sx, sy) = fit.transform.apply(nx, ny);
                            if !(0.0..=1.0).contains(&sx) || !(0.0..=1.0).contains(&sy) {
                                continue;
                            }
                            let still_sdr = sample_bilinear(
                                anchor.sdr_luma,
                                anchor.still_size,
                                sx * anchor.still_size.0 as f64 - 0.5,
                                sy * anchor.still_size.1 as f64 - 0.5,
                            )[0];
                            let still_hdr = sample_bilinear(
                                anchor.hdr_luma,
                                anchor.still_size,
                                sx * anchor.still_size.0 as f64 - 0.5,
                                sy * anchor.still_size.1 as f64 - 0.5,
                            )[0];
                            let vid_y = video_luma[idx][y * w + x][0];
                            if still_sdr > 0.01 && still_hdr > 0.01 && vid_y > 0.005 {
                                // Still HDR / still SDR gain in stops (EV), relative to
                                // what the video already preserved above SDR white.
                                let still_boost_ev = (still_hdr / still_sdr).max(1.0).log2();
                                let video_hdr_ev = vid_y.max(1.0).log2();
                                let residual_ev = (still_boost_ev - video_hdr_ev).clamp(-1.0, 3.0);
                                obs_delta[y * w + x] = residual_ev;
                                // Weight higher on well-exposed regions and matching local brightness.
                                let w_px = (still_sdr.min(1.0) * 0.8 + 0.2).clamp(0.1, 1.0);
                                obs_weight[y * w + x] = w_px;
                                valid_boosts.push(f64::from(residual_ev));
                            }
                        }
                    }
                    if valid_boosts.len() >= (w * h) / 8 {
                        valid_boosts.sort_by(|a, b| a.total_cmp(b));
                        still_median_boost_ev = valid_boosts[valid_boosts.len() / 2];
                        let sem = semantic_guides.and_then(|g| g.get(idx));
                        let grid = fit_lowfreq_delta_grid(&obs_delta, &obs_weight, size, sem);
                        anchor_delta_field = Some(eval_lowfreq_grid(&grid, size));
                        still_anchor_used = true;
                    }
                }
            }
        }
    }

    // Build per-frame low-frequency delta fields via motion propagation from anchor
    // (or bidirectional temporal smoothing of self_deltas when no still anchor).
    let mut delta_fields = self_deltas.clone();
    if let Some(anchor_field) = anchor_delta_field {
        delta_fields[anchor_idx] = anchor_field;
        // Propagate forward: anchor_idx -> n-1
        for t in (anchor_idx + 1)..n {
            let tf = motion.step_to_prev[t];
            let corr = motion.step_correlation[t];
            let prev_delta = delta_fields[t - 1].clone();
            let prev_log = &log_luma[t - 1];
            let curr_log = &log_luma[t];
            let curr_self = &self_deltas[t];
            let mut obs = vec![0.0_f32; w * h];
            let mut wts = vec![0.0_f32; w * h];
            for y in 0..h {
                let ny = (y as f64 + 0.5) / h as f64;
                for x in 0..w {
                    let i = y * w + x;
                    let nx = (x as f64 + 0.5) / w as f64;
                    let (px, py) = tf.apply(nx, ny);
                    if let (Some(warped_d), Some(warped_l)) = (
                        sample_scalar_bilinear(&prev_delta, size, px, py),
                        sample_scalar_bilinear(prev_log, size, px, py),
                    ) {
                        let ldiff = (curr_log[i] - warped_l).abs();
                        let conf = if corr >= 0.35 {
                            (-ldiff * ldiff / (2.0 * 0.45 * 0.45)).exp()
                        } else {
                            0.25 * (-ldiff * ldiff / (2.0 * 0.45 * 0.45)).exp()
                        };
                        obs[i] = conf * warped_d + (1.0 - conf) * curr_self[i];
                        wts[i] = 0.25 + 0.75 * conf;
                    } else {
                        obs[i] = curr_self[i];
                        wts[i] = 0.25;
                    }
                }
            }
            let sem = semantic_guides.and_then(|g| g.get(t));
            let grid = fit_lowfreq_delta_grid(&obs, &wts, size, sem);
            delta_fields[t] = eval_lowfreq_grid(&grid, size);
        }
        // Propagate backward: anchor_idx -> 0
        for t in (0..anchor_idx).rev() {
            let tf_inv = motion.step_to_prev[t + 1].inverse();
            let corr = motion.step_correlation[t + 1];
            let next_delta = delta_fields[t + 1].clone();
            let next_log = &log_luma[t + 1];
            let curr_log = &log_luma[t];
            let curr_self = &self_deltas[t];
            let mut obs = vec![0.0_f32; w * h];
            let mut wts = vec![0.0_f32; w * h];
            for y in 0..h {
                let ny = (y as f64 + 0.5) / h as f64;
                for x in 0..w {
                    let i = y * w + x;
                    let nx = (x as f64 + 0.5) / w as f64;
                    let (nx_next, ny_next) = tf_inv.apply(nx, ny);
                    if let (Some(warped_d), Some(warped_l)) = (
                        sample_scalar_bilinear(&next_delta, size, nx_next, ny_next),
                        sample_scalar_bilinear(next_log, size, nx_next, ny_next),
                    ) {
                        let ldiff = (curr_log[i] - warped_l).abs();
                        let conf = if corr >= 0.35 {
                            (-ldiff * ldiff / (2.0 * 0.45 * 0.45)).exp()
                        } else {
                            0.25 * (-ldiff * ldiff / (2.0 * 0.45 * 0.45)).exp()
                        };
                        obs[i] = conf * warped_d + (1.0 - conf) * curr_self[i];
                        wts[i] = 0.25 + 0.75 * conf;
                    } else {
                        obs[i] = curr_self[i];
                        wts[i] = 0.25;
                    }
                }
            }
            let sem = semantic_guides.and_then(|g| g.get(t));
            let grid = fit_lowfreq_delta_grid(&obs, &wts, size, sem);
            delta_fields[t] = eval_lowfreq_grid(&grid, size);
        }
    } else if n > 1 {
        // Pure-video fallback: gentle bidirectional temporal smoothing of delta_fields
        // to eliminate frame-to-frame exposure flicker on static backgrounds.
        for t in 1..n {
            for i in 0..(w * h) {
                delta_fields[t][i] = 0.7 * delta_fields[t][i] + 0.3 * delta_fields[t - 1][i];
            }
        }
        for t in (0..n - 1).rev() {
            for i in 0..(w * h) {
                delta_fields[t][i] = 0.7 * delta_fields[t][i] + 0.3 * delta_fields[t + 1][i];
            }
        }
    }

    // Apply low-frequency gain 2^(Delta_t^low) to current-frame linear RGB,
    // preserving 100% of current-frame high-frequency spatial detail & chromaticity.
    let mut scene_rgb_frames = Vec::with_capacity(n);
    let mut frame_peak_boost = Vec::with_capacity(n);
    for t in 0..n {
        let src = &video_rgb_frames[t];
        let delta = &delta_fields[t];
        let mut dst = Vec::with_capacity(src.len());
        let mut max_gain = 1.0_f32;
        for (px, &d_ev) in src.as_chunks::<3>().0.iter().zip(delta) {
            let gain = 2.0_f32.powf(d_ev.clamp(-1.5, 3.5));
            if gain > max_gain {
                max_gain = gain;
            }
            dst.push((px[0] * gain).max(0.0));
            dst.push((px[1] * gain).max(0.0));
            dst.push((px[2] * gain).max(0.0));
        }
        scene_rgb_frames.push(dst);
        frame_peak_boost.push(max_gain);
    }

    Ok(LiveSceneReconstruction {
        scene_rgb_frames,
        still_anchor_used,
        still_registration_correlation: still_corr,
        still_anchor_median_boost_ev: still_median_boost_ev,
        frame_peak_boost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_textured_frame(w: usize, h: usize, shift_x: usize, highlight: f32) -> Vec<f32> {
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let fx = (x + shift_x) as f32;
                let fy = y as f32;
                let tex = ((0.25 * fx + 0.19 * fy).sin() * (0.43 * fy).cos()
                    + (0.11 * fx - 0.33 * fy).sin())
                    * 0.12
                    + 0.30;
                let v = if y < h / 3 {
                    (highlight + tex * 0.15).max(0.05)
                } else {
                    tex.max(0.05)
                };
                rgb.push(v);
                rgb.push(v * 0.95);
                rgb.push(v * 0.90);
            }
        }
        rgb
    }

    #[test]
    fn matte_stabilizer_preserves_empty_scenes_and_reduces_temporal_jitter() {
        let size = (64, 48);
        let frames: Vec<Vec<f32>> = (0..5)
            .map(|_| synthetic_textured_frame(size.0, size.1, 0, 0.8))
            .collect();
        let lumas: Vec<Vec<[f32; 1]>> = frames
            .iter()
            .map(|f| linear_rec2020_luminance(f).unwrap())
            .collect();
        let motion = LiveVideoMotionChain::estimate(&lumas, size).unwrap();

        // Empty scene stays strictly empty (zero hallucination).
        let empty = vec![vec![0_u8; size.0 * size.1]; 5];
        let stabilized_empty =
            stabilize_live_matte_sequence(&empty, size, &lumas, size, &motion).unwrap();
        assert!(stabilized_empty.iter().all(|m| m.iter().all(|&v| v == 0)));

        // Flickering person region in center becomes temporally smoother.
        let mut raw = Vec::new();
        for t in 0..5 {
            let mut m = vec![0_u8; size.0 * size.1];
            let val = if t % 2 == 0 { 230 } else { 150 };
            for y in 16..32 {
                for x in 20..44 {
                    m[y * size.0 + x] = val;
                }
            }
            raw.push(m);
        }
        let stabilized = stabilize_live_matte_sequence(&raw, size, &lumas, size, &motion).unwrap();
        let center = 24 * size.0 + 32;
        let raw_diff = (i32::from(raw[2][center]) - i32::from(raw[1][center])).abs();
        let stab_diff = (i32::from(stabilized[2][center]) - i32::from(stabilized[1][center])).abs();
        assert!(
            stab_diff < raw_diff,
            "expected temporal stabilization to reduce flicker ({stab_diff} vs {raw_diff})"
        );
    }

    #[test]
    fn joint_still_video_scene_reconstruction_anchors_hdr_and_falls_back_cleanly() {
        let size = (64, 48);
        let frames: Vec<Vec<f32>> = (0..4)
            .map(|_| synthetic_textured_frame(size.0, size.1, 0, 0.9))
            .collect();
        let sdr_luma = linear_rec2020_luminance(&frames[1]).unwrap();
        // Still HDR has 4x (+2 EV) highlight boost in the top sky band.
        let hdr_luma: Vec<[f32; 1]> = sdr_luma
            .iter()
            .enumerate()
            .map(|(idx, &[y])| {
                let row = idx / size.0;
                if row < size.1 / 3 {
                    [y * 4.0]
                } else {
                    [y]
                }
            })
            .collect();
        let anchor = LiveStillSceneAnchor {
            sdr_luma: &sdr_luma,
            hdr_luma: &hdr_luma,
            still_size: size,
            still_frame_index: 1,
        };
        let result = reconstruct_live_scene_sequence(&frames, size, Some(&anchor), None).unwrap();
        assert!(result.still_anchor_used);
        assert!(result.still_registration_correlation.unwrap() > 0.9);
        // Top highlight region should receive meaningful positive boost across propagated frames.
        let top_px = 4 * size.0 + 32;
        assert!(result.scene_rgb_frames[1][top_px * 3] > frames[1][top_px * 3] * 1.5);
        assert!(result.scene_rgb_frames[3][top_px * 3] > frames[3][top_px * 3] * 1.3);

        // Uncorrelated/inverted still fails registration and falls back cleanly.
        let bad_sdr: Vec<[f32; 1]> = (0..size.0 * size.1)
            .map(|i| {
                [if (i * 7 + (i / size.0) * 13) % 2 == 0 {
                    0.9
                } else {
                    0.05
                }]
            })
            .collect();
        let bad_anchor = LiveStillSceneAnchor {
            sdr_luma: &bad_sdr,
            hdr_luma: &hdr_luma,
            still_size: size,
            still_frame_index: 1,
        };
        let fallback =
            reconstruct_live_scene_sequence(&frames, size, Some(&bad_anchor), None).unwrap();
        assert!(!fallback.still_anchor_used);
        assert_eq!(fallback.scene_rgb_frames.len(), 4);
    }
}
