//! Clean-room CPU Texture Styles statistics, landmark geometry, and bipartite
//! face-to-instance matching for cross-platform still-image inference.
//!
//! All spatial weighting surfaces (cheek glare attenuation and under-eye
//! crescents) are generated analytically from anatomical landmark geometry. No
//! third-party or firmware lookup tables are embedded.

use std::collections::BTreeMap;

use xdremux_format::f16;

use crate::apple_texture::AppleTextureValue;

/// Normalized rectangle in upright display coordinates (`[0, 1]`, top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureNormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl TextureNormalizedRect {
    pub fn is_valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            && self.width > 0.0
            && self.height > 0.0
    }

    pub fn clamped_unit(self) -> Self {
        let x0 = self.x.clamp(0.0, 1.0);
        let y0 = self.y.clamp(0.0, 1.0);
        let x1 = (self.x + self.width).clamp(x0, 1.0);
        let y1 = (self.y + self.height).clamp(y0, 1.0);
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

/// Normalized 2D point in upright display coordinates (`[0, 1]`, top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureNormalizedPoint {
    pub x: f64,
    pub y: f64,
}

impl TextureNormalizedPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Signed head Euler pose in degrees (`faceUnitOfAngle = 0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureFacePoseDegrees {
    pub pitch: f64,
    pub yaw: f64,
    pub roll: f64,
}

impl TextureFacePoseDegrees {
    pub fn is_valid(self) -> bool {
        [self.pitch, self.yaw, self.roll]
            .into_iter()
            .all(|angle| angle.is_finite() && angle.abs() <= 360.0)
    }
}

/// One detected face in upright display coordinates using the 76-point landmark
/// topology (`faceLandmarkType = 1`):
/// - `0..=6`: image-left eye (6 contour + pupil center)
/// - `7..=13`: image-right eye (6 contour + pupil center)
/// - `14..=19`: image-left eyebrow
/// - `20..=25`: image-right eyebrow
/// - `26..=39`: outer lips
/// - `40..=45`: inner lips
/// - `46..=58`: nose (`46` bridge top, `47` mid-bridge)
/// - `59..=75`: jawline contour (`59` image-right temple, `67` chin, `75` image-left temple)
#[derive(Debug, Clone, PartialEq)]
pub struct TextureFaceObservation {
    pub face_roi: TextureNormalizedRect,
    /// Detector confidence in `[0, 1]`, carried verbatim from the observation.
    pub confidence: f64,
    pub pose: TextureFacePoseDegrees,
    pub landmarks_76: [TextureNormalizedPoint; 76],
}

/// Shared L8 semantic masks in upright display coordinates (`width * height`).
#[derive(Debug, Clone, Copy)]
pub struct TextureMaskSet<'a> {
    pub width: usize,
    pub height: usize,
    pub face_skin: &'a [u8],
    pub skin: &'a [u8],
    pub person_instance: &'a [u8],
    pub hair: &'a [u8],
    pub nose: &'a [u8],
    pub lips: &'a [u8],
    pub glasses: &'a [u8],
    pub ears: &'a [u8],
    pub tattoos: &'a [u8],
}

impl<'a> TextureMaskSet<'a> {
    fn validate(&self) -> Result<(), &'static str> {
        if self.width == 0 || self.height == 0 {
            return Err("Texture mask dimensions must be non-zero");
        }
        let expected = self
            .width
            .checked_mul(self.height)
            .ok_or("Texture mask dimensions overflow")?;
        for plane in [
            self.face_skin,
            self.skin,
            self.person_instance,
            self.hair,
            self.nose,
            self.lips,
            self.glasses,
            self.ears,
            self.tattoos,
        ] {
            if plane.len() != expected {
                return Err("Texture L8 mask buffer size does not match width * height");
            }
        }
        Ok(())
    }
}

/// Measured Mattify group statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MattifyStats {
    pub average_face_color: [f32; 3],
    pub highlights_to_mask_ratio: f32,
    pub skip_person: bool,
}

/// Measured UnderEyeBrightening group statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnderEyeStats {
    pub left_eye_average_color: [f32; 3],
    pub left_eye_luma_variance: f32,
    pub left_eye_is_bi_modal: bool,
    pub right_eye_average_color: [f32; 3],
    pub right_eye_luma_variance: f32,
    pub right_eye_is_bi_modal: bool,
}

/// Measured SkinSmoothingStandalone group statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkinSmoothStats {
    pub average_face_colour: [f32; 3],
    pub face_roughness: f32,
    pub skip_person: bool,
}

/// Complete three-group Texture statistics for one matched person.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TexturePersonStats {
    pub mattify: MattifyStats,
    pub under_eye: UnderEyeStats,
    pub skin_smooth: SkinSmoothStats,
}

/// One optimal assignment edge between a detected face and a person instance mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceInstanceMatch {
    pub face_index: usize,
    pub instance_index: usize,
    pub face_probability_overlap: f64,
}

const MIN_FACE_INSTANCE_OVERLAP: f64 = 0.02;
const MATTIFY_GRID_W: usize = 512;
const MATTIFY_GRID_H: usize = 384;
const SKIN_SMOOTH_GRID: usize = 64;
const MIN_SKIN_ROUGHNESS: f32 = 0.005;
const MATTIFY_HIGHLIGHT_THRESHOLD: f32 = 0.969_726_56;

/// Smooth Hermite interpolation clamped to `[0, 1]`.
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-12 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Clean-room analytical cheek glare-attenuation dome in local normalized cheek
/// coordinates `(u, v) in [0, 1]^2`.
///
/// Produces a smooth C1 elliptical dome peaking near the mid-cheek center and
/// rolling off smoothly to zero near the outer contour.
pub fn analytical_cheek_attenuation(u: f32, v: f32) -> f32 {
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return 0.0;
    }
    let du = (u - 0.50) / 0.44;
    let dv = (v - 0.46) / 0.44;
    let r = (du * du + dv * dv).sqrt();
    1.0 - smoothstep(0.22, 1.0, r)
}

/// Clean-room analytical under-eye crescent weighting surface in local
/// normalized eye-ROI coordinates `(u, v) in [0, 1]^2`.
///
/// The crescent follows a gentle concave arc beneath the lower eyelid (`v`
/// increasing downward) with soft C1 falloff at inner/outer corners and lower
/// cheek boundary.
pub fn analytical_under_eye_crescent(u: f32, v: f32) -> f32 {
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return 0.0;
    }
    // Slight inward bias and gentle upward curvature toward the corners.
    let horiz = (u - 0.50) / 0.46;
    if horiz.abs() >= 1.0 {
        return 0.0;
    }
    let arc_center_v = 0.52 - 0.14 * horiz * horiz;
    let half_thickness = 0.30 * (1.0 - 0.35 * horiz * horiz);
    let vert = (v - arc_center_v) / half_thickness.max(0.08);
    let r = (horiz * horiz + vert * vert).sqrt();
    let base = 1.0 - smoothstep(0.18, 1.0, r);
    // Keep weight zero right along the upper eyelid margin.
    let lid_clearance = smoothstep(0.12, 0.28, v);
    (base * lid_clearance).clamp(0.0, 1.0)
}

/// Bilinear sample of an L8 plane at normalized coordinates `(u, v) in [0, 1]^2`.
fn sample_l8_bilinear(plane: &[u8], width: usize, height: usize, u: f32, v: f32) -> f32 {
    let x = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
    let y = (v * height as f32 - 0.5).clamp(0.0, (height - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let p00 = f32::from(plane[y0 * width + x0]) / 255.0;
    let p10 = f32::from(plane[y0 * width + x1]) / 255.0;
    let p01 = f32::from(plane[y1 * width + x0]) / 255.0;
    let p11 = f32::from(plane[y1 * width + x1]) / 255.0;
    let top = p00 * (1.0 - fx) + p10 * fx;
    let bot = p01 * (1.0 - fx) + p11 * fx;
    top * (1.0 - fy) + bot * fy
}

/// Bilinear sample of a packed `f32` RGB buffer (`width * height * 3`).
fn sample_rgb_f32_bilinear(rgb: &[f32], width: usize, height: usize, u: f32, v: f32) -> [f32; 3] {
    let x = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
    let y = (v * height as f32 - 0.5).clamp(0.0, (height - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let i00 = (y0 * width + x0) * 3;
    let i10 = (y0 * width + x1) * 3;
    let i01 = (y1 * width + x0) * 3;
    let i11 = (y1 * width + x1) * 3;

    [
        rgb[i00] * w00 + rgb[i10] * w10 + rgb[i01] * w01 + rgb[i11] * w11,
        rgb[i00 + 1] * w00 + rgb[i10 + 1] * w10 + rgb[i01 + 1] * w01 + rgb[i11 + 1] * w11,
        rgb[i00 + 2] * w00 + rgb[i10 + 2] * w10 + rgb[i01 + 2] * w01 + rgb[i11 + 2] * w11,
    ]
}

fn sample_f32_grid_bilinear(grid: &[f32], width: usize, height: usize, u: f32, v: f32) -> f32 {
    let x = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
    let y = (v * height as f32 - 0.5).clamp(0.0, (height - 1) as f32);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let p00 = grid[y0 * width + x0];
    let p10 = grid[y0 * width + x1];
    let p01 = grid[y1 * width + x0];
    let p11 = grid[y1 * width + x1];
    (p00 * (1.0 - fx) + p10 * fx) * (1.0 - fy) + (p01 * (1.0 - fx) + p11 * fx) * fy
}

/// Derive an extended face ROI that includes the forehead by reflecting the
/// chin landmark (`lm[67]`) across the temple axis (`lm[59]`–`lm[75]`), with
/// nasal-bridge (`lm[46]`) compensation under profile yaw.
pub fn compute_extended_face_roi(
    face_roi: TextureNormalizedRect,
    landmarks_76: &[TextureNormalizedPoint; 76],
    yaw_deg: f64,
) -> TextureNormalizedRect {
    let temple_right = landmarks_76[59];
    let chin = landmarks_76[67];
    let temple_left = landmarks_76[75];
    let nose_top = landmarks_76[46];

    let mid_x = 0.5 * (temple_right.x + temple_left.x);
    let mid_y = 0.5 * (temple_right.y + temple_left.y);
    let mut forehead_x = 2.0 * mid_x - chin.x;
    let mut forehead_y = 2.0 * mid_y - chin.y;

    let yaw_rad = yaw_deg.to_radians();
    if yaw_rad.abs() > 0.25 {
        forehead_x = 0.5 * (forehead_x + (2.0 * nose_top.x - chin.x));
        forehead_y = 0.5 * (forehead_y + (2.0 * nose_top.y - chin.y));
    }

    let mut min_x = face_roi.x.min(forehead_x);
    let mut min_y = face_roi.y.min(forehead_y);
    let mut max_x = (face_roi.x + face_roi.width).max(forehead_x);
    let mut max_y = (face_roi.y + face_roi.height).max(forehead_y);
    for point in landmarks_76 {
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }

    TextureNormalizedRect {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(face_roi.width),
        height: (max_y - min_y).max(face_roi.height),
    }
    .clamped_unit()
}

/// Evaluate an analytical cheek weight field across a landmark polygon bounded
/// by `[nose_bridge, brow_inner, brow_peak, brow_outer, temple, cheek_upper, cheek_mid, cheek_lower]`.
fn evaluate_cheek_region_weight(
    u: f32,
    v: f32,
    landmarks: &[TextureNormalizedPoint; 76],
    indices: [usize; 8],
) -> f32 {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut poly = [(0.0_f32, 0.0_f32); 8];
    for (slot, idx) in poly.iter_mut().zip(indices) {
        let px = landmarks[idx].x as f32;
        let py = landmarks[idx].y as f32;
        *slot = (px, py);
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    let span_x = max_x - min_x;
    let span_y = max_y - min_y;
    if span_x <= 1e-6 || span_y <= 1e-6 || u < min_x || u > max_x || v < min_y || v > max_y {
        return 0.0;
    }

    // Check triangle fan around poly[0] (nasal bridge anchor) to stay strictly
    // inside the anatomical cheek contour.
    let p0 = poly[0];
    let mut inside_fan = false;
    for t in 0..6 {
        let p1 = poly[t + 1];
        let p2 = poly[t + 2];
        let v0x = p1.0 - p0.0;
        let v0y = p1.1 - p0.1;
        let v1x = p2.0 - p0.0;
        let v1y = p2.1 - p0.1;
        let det = v0x * v1y - v0y * v1x;
        if det.abs() <= 1e-10 {
            continue;
        }
        let dx = u - p0.0;
        let dy = v - p0.1;
        let a = (dx * v1y - dy * v1x) / det;
        let b = (v0x * dy - v0y * dx) / det;
        if a >= 0.0 && b >= 0.0 && a + b <= 1.0 {
            inside_fan = true;
            break;
        }
    }
    if !inside_fan {
        return 0.0;
    }

    let local_u = (u - min_x) / span_x;
    let local_v = (v - min_y) / span_y;
    analytical_cheek_attenuation(local_u, local_v)
}

/// Compute yaw-dependent cheek emphasis weights. Between 10° and 60° of yaw,
/// the turned-away cheek smoothly fades out while the visible cheek remains active.
fn cheek_yaw_weights(yaw_deg: f64) -> (f32, f32) {
    let abs_yaw = yaw_deg.abs() as f32;
    let fade = 1.0 - smoothstep(10.0, 60.0, abs_yaw);
    if yaw_deg > 10.0 {
        // Head turned toward viewer-right: viewer-right cheek turns away,
        // viewer-left cheek remains prominent.
        (fade, 1.0)
    } else if yaw_deg < -10.0 {
        (1.0, fade)
    } else {
        (1.0, 1.0)
    }
}

/// Compute clean-room `Mattify` statistics on a linear Display P3 `f32` image.
pub fn compute_mattify_stats(
    linear_p3_rgb: &[f32],
    masks: &TextureMaskSet<'_>,
    face: &TextureFaceObservation,
) -> Result<MattifyStats, &'static str> {
    masks.validate()?;
    let expected_rgb = masks
        .width
        .checked_mul(masks.height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or("linear RGB buffer dimensions overflow")?;
    if linear_p3_rgb.len() != expected_rgb {
        return Err("linear Display P3 buffer length does not match width * height * 3");
    }

    // Anatomical cheek contours:
    // Image-right cheek (person's left) and image-left cheek (person's right).
    const RIGHT_CHEEK_INDICES: [usize; 8] = [47, 22, 24, 20, 59, 60, 61, 62];
    const LEFT_CHEEK_INDICES: [usize; 8] = [47, 16, 18, 14, 75, 74, 73, 72];
    let (right_yaw_weight, left_yaw_weight) = cheek_yaw_weights(face.pose.yaw);

    // Stage 1: build 512x384 valid mask and cheek-attenuated aggregate mask.
    let grid_len = MATTIFY_GRID_W * MATTIFY_GRID_H;
    let mut valid_grid = vec![0.0_f32; grid_len];
    let mut agg_grid = vec![0.0_f32; grid_len];
    for gy in 0..MATTIFY_GRID_H {
        let v = (gy as f32 + 0.5) / MATTIFY_GRID_H as f32;
        for gx in 0..MATTIFY_GRID_W {
            let u = (gx as f32 + 0.5) / MATTIFY_GRID_W as f32;
            let face_s = sample_l8_bilinear(masks.face_skin, masks.width, masks.height, u, v);
            let inst_s = sample_l8_bilinear(masks.person_instance, masks.width, masks.height, u, v);
            let idx = gy * MATTIFY_GRID_W + gx;
            if face_s <= 0.0 || inst_s <= 0.0 {
                continue;
            }
            let glasses_s = sample_l8_bilinear(masks.glasses, masks.width, masks.height, u, v);
            let ears_s = sample_l8_bilinear(masks.ears, masks.width, masks.height, u, v);
            let lips_s = sample_l8_bilinear(masks.lips, masks.width, masks.height, u, v);
            let tattoos_s = sample_l8_bilinear(masks.tattoos, masks.width, masks.height, u, v);
            let exclusions = glasses_s + 0.5 * ears_s + lips_s + tattoos_s;
            let valid_m = ((face_s - exclusions).clamp(0.0, 1.0) * inst_s).clamp(0.0, 1.0);
            valid_grid[idx] = valid_m;
            if valid_m <= 0.0 {
                continue;
            }

            let nose_s = sample_l8_bilinear(masks.nose, masks.width, masks.height, u, v);
            let ref_right = if right_yaw_weight > 0.0 {
                right_yaw_weight
                    * evaluate_cheek_region_weight(u, v, &face.landmarks_76, RIGHT_CHEEK_INDICES)
            } else {
                0.0
            };
            let ref_left = if left_yaw_weight > 0.0 {
                left_yaw_weight
                    * evaluate_cheek_region_weight(u, v, &face.landmarks_76, LEFT_CHEEK_INDICES)
            } else {
                0.0
            };
            let ref_cheek = ref_right.max(ref_left);
            let cheek_excl = (ref_cheek * 0.3 - nose_s).clamp(0.0, 1.0);
            agg_grid[idx] = (1.0 - cheek_excl) * valid_m;
        }
    }

    // Stage 2: sample inside extendedFaceROI to compute 60%..95% min3 quantiles,
    // quantized average face color, and highlight ratio.
    let ext_roi = compute_extended_face_roi(face.face_roi, &face.landmarks_76, face.pose.yaw);
    if !ext_roi.is_valid() {
        return Ok(MattifyStats {
            average_face_color: [0.0; 3],
            highlights_to_mask_ratio: 0.0,
            skip_person: false,
        });
    }

    let mut min3_hist = [0_u64; 256];
    let mut min3_total = 0_u64;
    let mut sampled_rgb = Vec::with_capacity(grid_len);
    let mut sampled_gray = Vec::with_capacity(grid_len);
    let mut mask_bin_count = 0_u64;
    let mut highlight_count = 0_u64;

    for gy in 0..MATTIFY_GRID_H {
        let rv = (gy as f32 + 0.5) / MATTIFY_GRID_H as f32;
        let v = ext_roi.y as f32 + rv * ext_roi.height as f32;
        for gx in 0..MATTIFY_GRID_W {
            let ru = (gx as f32 + 0.5) / MATTIFY_GRID_W as f32;
            let u = ext_roi.x as f32 + ru * ext_roi.width as f32;
            let vm = sample_f32_grid_bilinear(&valid_grid, MATTIFY_GRID_W, MATTIFY_GRID_H, u, v);
            let am = sample_f32_grid_bilinear(&agg_grid, MATTIFY_GRID_W, MATTIFY_GRID_H, u, v);

            let rgb = sample_rgb_f32_bilinear(linear_p3_rgb, masks.width, masks.height, u, v);
            let min3 = rgb[0].min(rgb[1]).min(rgb[2]);
            let gray = if am > 0.3 && vm > 0.0 && min3 > 0.0 {
                let q = (min3.clamp(0.0, 1.0) * 255.0).round() as usize;
                if q > 0 {
                    min3_hist[q.min(255)] += 1;
                    min3_total += 1;
                }
                q as f32 / 255.0
            } else {
                0.0
            };

            if am > 0.3 && vm > 0.7 {
                mask_bin_count += 1;
                if 0.5 * (rgb[0] + rgb[1]) > MATTIFY_HIGHLIGHT_THRESHOLD {
                    highlight_count += 1;
                }
            }

            sampled_rgb.push(rgb);
            sampled_gray.push(gray);
        }
    }

    let (lo, hi) = if min3_total > 0 {
        let mut cum = 0_u64;
        let mut c_lo = 0_usize;
        let mut c_hi = 0_usize;
        for count in min3_hist {
            cum += count;
            let ratio = cum as f64 / min3_total as f64;
            if ratio < 0.60 {
                c_lo += 1;
            }
            if ratio < 0.95 {
                c_hi += 1;
            }
        }
        let lo = ((c_lo.min(254) as f32 + 0.5) / 255.0 + 1.0 / 255.0).max(0.1);
        let hi = ((c_hi.min(254) as f32 + 0.5) / 255.0 + 1.0 / 255.0).min(0.95);
        (lo, hi)
    } else {
        (0.1, 0.95)
    };

    let mut rgb_hist = [[0_u64; 256]; 3];
    for (rgb, &gray) in sampled_rgb.iter().zip(sampled_gray.iter()) {
        if gray > lo && gray < hi {
            for c in 0..3 {
                // Quantize through 10-bit saturation before 8-bit histogram binning.
                let q10 = (rgb[c].clamp(0.0, 1.0) * 1023.0).round() / 1023.0;
                let bin = (q10 * 255.0).floor().clamp(0.0, 255.0) as usize;
                rgb_hist[c][bin] += 1;
            }
        }
    }

    let mut average_face_color = [0.0_f32; 3];
    for c in 0..3 {
        let mut weighted_sum = 0_u64;
        let mut total_count = 0_u64;
        for (bin, &count) in rgb_hist[c].iter().enumerate() {
            weighted_sum += (bin as u64) * count;
            total_count += count;
        }
        if let Some(mean_bin) = weighted_sum.checked_div(total_count) {
            average_face_color[c] = mean_bin as f32 / 255.0;
        }
    }

    let highlights_to_mask_ratio = if mask_bin_count > 0 {
        highlight_count as f32 / mask_bin_count as f32
    } else {
        0.0
    };

    Ok(MattifyStats {
        average_face_color,
        highlights_to_mask_ratio,
        skip_person: false,
    })
}

/// Derive anatomical right-eye (viewer-left, landmarks `0..=6`) and left-eye
/// (viewer-right, landmarks `7..=13`) under-eye ROIs in normalized display space.
pub fn derive_under_eye_rois(
    landmarks_76: &[TextureNormalizedPoint; 76],
    img_width: usize,
    img_height: usize,
) -> (TextureNormalizedRect, TextureNormalizedRect) {
    let aspect = img_width as f64 / img_height.max(1) as f64;
    let build_roi = |slice: &[TextureNormalizedPoint]| -> TextureNormalizedRect {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut mid_y = 0.0_f64;
        for p in slice {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            mid_y += p.y;
        }
        mid_y /= slice.len().max(1) as f64;
        let eye_w = (max_x - min_x).max(1e-4);
        let pad_x = eye_w * 0.45;
        let roi_w = eye_w + 2.0 * pad_x;
        // Under-eye region spans roughly 1.05x eye width vertically in pixel space.
        let roi_h = (roi_w * aspect * 0.92).max(eye_w * 0.75);
        TextureNormalizedRect {
            x: min_x - pad_x,
            y: mid_y,
            width: roi_w,
            height: roi_h,
        }
        .clamped_unit()
    };

    let right_eye_roi = build_roi(&landmarks_76[0..=6]);
    let left_eye_roi = build_roi(&landmarks_76[7..=13]);
    (right_eye_roi, left_eye_roi)
}

fn evaluate_single_eye_stats(
    linear_p3_rgb: &[f32],
    masks: &TextureMaskSet<'_>,
    roi: TextureNormalizedRect,
    flip_horizontal: bool,
) -> ([f32; 3], f32, bool) {
    if !roi.is_valid() {
        return ([0.0; 3], 0.0, false);
    }
    let dw = (roi.width * masks.width as f64).round().max(2.0) as usize;
    let dh = (roi.height * masks.height as f64).round().max(2.0) as usize;
    let steps_x = dw.div_ceil(2);
    let steps_y = dh.div_ceil(2);

    let mut sum_rgb = [0.0_f64; 3];
    let mut color_count = 0_u64;

    let mut sum_y = 0.0_f64;
    let mut sum_y2 = 0.0_f64;
    let mut luma_count = 0_u64;
    let mut luma_bins = [0_u32; 16];

    for gy in 0..steps_y {
        let tv = (gy * 2 + 1) as f32 / dh as f32;
        let iv = (roi.y as f32 + tv * roi.height as f32).clamp(0.0, 1.0);
        for gx in 0..steps_x {
            let tu = (gx * 2 + 1) as f32 / dw as f32;
            let iu = (roi.x as f32 + tu * roi.width as f32).clamp(0.0, 1.0);

            let face_s = sample_l8_bilinear(masks.face_skin, masks.width, masks.height, iu, iv);
            let inst_s =
                sample_l8_bilinear(masks.person_instance, masks.width, masks.height, iu, iv);
            let lips_s = sample_l8_bilinear(masks.lips, masks.width, masks.height, iu, iv);
            let ears_s = sample_l8_bilinear(masks.ears, masks.width, masks.height, iu, iv);
            let tattoos_s = sample_l8_bilinear(masks.tattoos, masks.width, masks.height, iu, iv);
            let glasses_s = sample_l8_bilinear(masks.glasses, masks.width, masks.height, iu, iv);
            let hair_s = sample_l8_bilinear(masks.hair, masks.width, masks.height, iu, iv);

            let valid_face = ((face_s - (lips_s + ears_s + tattoos_s + glasses_s + hair_s))
                * inst_s)
                .clamp(0.0, 1.0);
            if valid_face <= 0.5 {
                continue;
            }

            let nose_s = sample_l8_bilinear(masks.nose, masks.width, masks.height, iu, iv);
            let crescent_u = if flip_horizontal { 1.0 - tu } else { tu };
            let eye_ref = analytical_under_eye_crescent(crescent_u, tv) * (1.0 - nose_s);
            if eye_ref <= 0.1 {
                continue;
            }

            let rgb = sample_rgb_f32_bilinear(linear_p3_rgb, masks.width, masks.height, iu, iv);
            if eye_ref > 0.2 {
                sum_rgb[0] += f64::from(rgb[0]);
                sum_rgb[1] += f64::from(rgb[1]);
                sum_rgb[2] += f64::from(rgb[2]);
                color_count += 1;
            }

            let luma = (0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]).clamp(0.0, 1.0);
            sum_y += f64::from(luma);
            sum_y2 += f64::from(luma) * f64::from(luma);
            luma_count += 1;
            let bin = ((luma * 15.0).floor() as usize).min(15);
            luma_bins[bin] += 1;
        }
    }

    let average_color = if color_count > 0 {
        [
            f16::from_f64(sum_rgb[0] / color_count as f64).to_f32(),
            f16::from_f64(sum_rgb[1] / color_count as f64).to_f32(),
            f16::from_f64(sum_rgb[2] / color_count as f64).to_f32(),
        ]
    } else {
        [0.0; 3]
    };

    if luma_count == 0 {
        return (average_color, 0.0, false);
    }

    let n = luma_count as f64;
    let mean = sum_y / n;
    let variance = ((sum_y2 / n) - mean * mean).max(0.0) as f32;
    let is_bi_modal = detect_bimodal_16_bin_histogram(&luma_bins, luma_count);
    (average_color, variance, is_bi_modal)
}

/// 16-bin Otsu maximum between-class variance valley test for bimodal
/// under-eye shadow distributions.
pub fn detect_bimodal_16_bin_histogram(bins: &[u32; 16], total_count: u64) -> bool {
    if total_count == 0 {
        return false;
    }
    let n = total_count as f64;
    let mut probs = [0.0_f64; 16];
    let mut w0 = [0.0_f64; 16];
    let mut mu_cum = [0.0_f64; 16];
    for i in 0..16 {
        probs[i] = f64::from(bins[i]) / n;
        w0[i] = if i == 0 {
            probs[0]
        } else {
            w0[i - 1] + probs[i]
        };
        mu_cum[i] = if i == 0 {
            probs[0]
        } else {
            mu_cum[i - 1] + (i as f64 + 1.0) * probs[i]
        };
    }
    let mu_total = mu_cum[15];
    let mut between = [0.0_f64; 16];
    let mut max_between = f64::NEG_INFINITY;
    for i in 0..16 {
        let denom = w0[i] * (1.0 - w0[i]);
        let score = if denom > 1e-7 {
            let diff = mu_total * w0[i] - mu_cum[i];
            (diff * diff) / denom
        } else {
            0.0
        };
        between[i] = score;
        if score > max_between {
            max_between = score;
        }
    }

    let mut best_sum = 0_usize;
    let mut best_count = 0_usize;
    for (i, &score) in between.iter().enumerate() {
        if (score - max_between).abs() <= 1e-9 * max_between.abs().max(1.0) {
            best_sum += i;
            best_count += 1;
        }
    }
    let split = best_sum.checked_div(best_count).unwrap_or(0);

    let sum_sq: f64 = bins
        .iter()
        .map(|&count| f64::from(count) * f64::from(count))
        .sum();
    let rms = (sum_sq / 16.0).sqrt();
    let valley = f64::from(bins[split]);
    if valley >= rms {
        return false;
    }
    let peak_threshold = 1.25 * valley;
    let has_left_peak = bins[..split].iter().any(|&v| f64::from(v) > peak_threshold);
    let has_right_peak = bins
        .get(split + 1..)
        .is_some_and(|tail| tail.iter().any(|&v| f64::from(v) > peak_threshold));
    has_left_peak && has_right_peak
}

/// Compute clean-room `UnderEyeBrightening` statistics on a linear Display P3 image.
pub fn compute_under_eye_stats(
    linear_p3_rgb: &[f32],
    masks: &TextureMaskSet<'_>,
    face: &TextureFaceObservation,
) -> Result<UnderEyeStats, &'static str> {
    masks.validate()?;
    let expected_rgb = masks
        .width
        .checked_mul(masks.height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or("linear RGB buffer dimensions overflow")?;
    if linear_p3_rgb.len() != expected_rgb {
        return Err("linear Display P3 buffer length does not match width * height * 3");
    }

    let (right_roi, left_roi) =
        derive_under_eye_rois(&face.landmarks_76, masks.width, masks.height);
    let (right_avg, right_var, right_bi) =
        evaluate_single_eye_stats(linear_p3_rgb, masks, right_roi, false);
    let (left_avg, left_var, left_bi) =
        evaluate_single_eye_stats(linear_p3_rgb, masks, left_roi, true);

    Ok(UnderEyeStats {
        left_eye_average_color: left_avg,
        left_eye_luma_variance: left_var,
        left_eye_is_bi_modal: left_bi,
        right_eye_average_color: right_avg,
        right_eye_luma_variance: right_var,
        right_eye_is_bi_modal: right_bi,
    })
}

/// Separable small-radius Gaussian blur over a 2D `f32` grid (used to measure
/// high-frequency green-channel skin roughness inside `faceROI`).
fn gaussian_blur_2d(values: &[f32], side: usize, sigma: f32) -> Vec<f32> {
    let radius = (sigma * 2.5).ceil().clamp(1.0, 6.0) as usize;
    let mut kernel = Vec::with_capacity(radius * 2 + 1);
    let inv_two_sigma2 = 1.0 / (2.0 * sigma * sigma).max(1e-6);
    let mut sum = 0.0_f32;
    for offset in -(radius as isize)..=(radius as isize) {
        let d = offset as f32;
        let weight = (-d * d * inv_two_sigma2).exp();
        kernel.push(weight);
        sum += weight;
    }
    for weight in &mut kernel {
        *weight /= sum;
    }

    let mut horiz = vec![0.0_f32; side * side];
    for y in 0..side {
        for x in 0..side {
            let mut acc = 0.0_f32;
            for (ki, &w) in kernel.iter().enumerate() {
                let dx = ki as isize - radius as isize;
                let sx = (x as isize + dx).clamp(0, side as isize - 1) as usize;
                acc += values[y * side + sx] * w;
            }
            horiz[y * side + x] = acc;
        }
    }

    let mut out = vec![0.0_f32; side * side];
    for y in 0..side {
        for x in 0..side {
            let mut acc = 0.0_f32;
            for (ki, &w) in kernel.iter().enumerate() {
                let dy = ki as isize - radius as isize;
                let sy = (y as isize + dy).clamp(0, side as isize - 1) as usize;
                acc += horiz[sy * side + x] * w;
            }
            out[y * side + x] = acc;
        }
    }
    out
}

/// Compute clean-room `SkinSmoothingStandalone` statistics on a linear Display P3 image.
pub fn compute_skin_smooth_stats(
    linear_p3_rgb: &[f32],
    masks: &TextureMaskSet<'_>,
    face: &TextureFaceObservation,
) -> Result<SkinSmoothStats, &'static str> {
    masks.validate()?;
    let expected_rgb = masks
        .width
        .checked_mul(masks.height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or("linear RGB buffer dimensions overflow")?;
    if linear_p3_rgb.len() != expected_rgb {
        return Err("linear Display P3 buffer length does not match width * height * 3");
    }

    let roi = face.face_roi.clamped_unit();
    if !roi.is_valid() {
        return Ok(SkinSmoothStats {
            average_face_colour: [0.0; 3],
            face_roughness: MIN_SKIN_ROUGHNESS,
            skip_person: false,
        });
    }

    let use_face_skin = masks.face_skin.iter().any(|&v| v > 0);
    let primary_mask = if use_face_skin {
        masks.face_skin
    } else {
        masks.skin
    };

    let n = SKIN_SMOOTH_GRID;
    let total_samples = n * n;
    let mut colors = Vec::with_capacity(total_samples);
    let mut mask_vals = Vec::with_capacity(total_samples);
    let mut green_grid = Vec::with_capacity(total_samples);
    let mut min3_hist = [0_u64; 256];
    let mut valid_count = 0_u64;

    for iy in 0..n {
        let v = (roi.y + ((iy as f64 + 0.5) / n as f64) * roi.height) as f32;
        for ix in 0..n {
            let u = (roi.x + ((ix as f64 + 0.5) / n as f64) * roi.width) as f32;
            let m = sample_l8_bilinear(primary_mask, masks.width, masks.height, u, v);
            let rgb = sample_rgb_f32_bilinear(linear_p3_rgb, masks.width, masks.height, u, v);
            if m > 0.3 {
                let min3 = rgb[0].min(rgb[1]).min(rgb[2]).clamp(0.0, 1.0);
                let bin = (min3 * 255.0).floor().clamp(0.0, 255.0) as usize;
                min3_hist[bin] += 1;
                valid_count += 1;
            }
            colors.push(rgb);
            mask_vals.push(m);
            green_grid.push(rgb[1]);
        }
    }

    let (lo, hi) = if valid_count > 0 {
        let t_lo = (valid_count * 3) / 5;
        let t_hi = (valid_count * 19) / 20;
        let mut cum = 0_u64;
        let mut b_lo = 0_usize;
        let mut b_hi = 255_usize;
        let mut found_lo = false;
        let mut found_hi = false;
        for (bin, &count) in min3_hist.iter().enumerate() {
            cum += count;
            if !found_lo && cum > t_lo {
                b_lo = bin;
                found_lo = true;
            }
            if !found_hi && cum > t_hi {
                b_hi = bin;
                found_hi = true;
            }
        }
        let lo = (b_lo as f32 / 256.0 + 1.0 / 512.0).max(0.1);
        let hi = (b_hi as f32 / 256.0 + 1.0 / 512.0).min(0.95);
        (lo, hi)
    } else {
        (0.1, 0.95)
    };

    let blurred_green = gaussian_blur_2d(&green_grid, n, 1.25);

    let mut color_sum = [0.0_f64; 3];
    let mut color_count = 0_u64;
    let mut residual_sum = 0.0_f64;
    let mut weight_sum = 0.0_f64;

    for i in 0..total_samples {
        let m = mask_vals[i];
        let rgb = colors[i];
        if m > 0.0 {
            residual_sum += f64::from((rgb[1] - blurred_green[i]).abs() * m);
            weight_sum += f64::from(m);
        }
        if m > 0.3 {
            let min3 = rgb[0].min(rgb[1]).min(rgb[2]);
            if min3 > lo && min3 < hi {
                color_sum[0] += f64::from(rgb[0]);
                color_sum[1] += f64::from(rgb[1]);
                color_sum[2] += f64::from(rgb[2]);
                color_count += 1;
            }
        }
    }

    let average_face_colour = if color_count > 0 {
        [
            (color_sum[0] / color_count as f64) as f32,
            (color_sum[1] / color_count as f64) as f32,
            (color_sum[2] / color_count as f64) as f32,
        ]
    } else {
        [0.0; 3]
    };
    let face_roughness = if weight_sum > 0.0 {
        ((residual_sum / weight_sum) as f32).max(MIN_SKIN_ROUGHNESS)
    } else {
        MIN_SKIN_ROUGHNESS
    };

    Ok(SkinSmoothStats {
        average_face_colour,
        face_roughness,
        skip_person: false,
    })
}

/// Compute all three Texture `imageStats` groups for a single person.
pub fn compute_texture_person_stats(
    linear_p3_rgb: &[f32],
    masks: &TextureMaskSet<'_>,
    face: &TextureFaceObservation,
) -> Result<TexturePersonStats, &'static str> {
    Ok(TexturePersonStats {
        mattify: compute_mattify_stats(linear_p3_rgb, masks, face)?,
        under_eye: compute_under_eye_stats(linear_p3_rgb, masks, face)?,
        skin_smooth: compute_skin_smooth_stats(linear_p3_rgb, masks, face)?,
    })
}

/// Maximum-weight rectangular bipartite assignment between detected faces and
/// distinct person instance masks using the Hungarian algorithm with explicit
/// zero-weight unmatched columns.
///
/// Only edges with `face_probability_overlap >= 0.02` are eligible.
pub fn match_faces_to_person_instances(
    face_rois: &[TextureNormalizedRect],
    instance_masks: &[&[u8]],
    width: usize,
    height: usize,
) -> Result<Vec<FaceInstanceMatch>, &'static str> {
    if width == 0 || height == 0 {
        return Err("instance mask dimensions must be non-zero");
    }
    let expected = width
        .checked_mul(height)
        .ok_or("instance mask dimensions overflow")?;
    for mask in instance_masks {
        if mask.len() != expected {
            return Err("instance mask length does not match width * height");
        }
    }
    let n = face_rois.len();
    let k = instance_masks.len();
    if n == 0 || k == 0 {
        return Ok(Vec::new());
    }

    let m = k + n;
    let mut weights = vec![0.0_f64; (n + 1) * (m + 1)];
    for (face_idx, roi) in face_rois.iter().enumerate() {
        let clamped = roi.clamped_unit();
        if !clamped.is_valid() {
            continue;
        }
        let x0 = (clamped.x * width as f64).floor().clamp(0.0, width as f64) as usize;
        let x1 = ((clamped.x + clamped.width) * width as f64)
            .ceil()
            .clamp(0.0, width as f64) as usize;
        let y0 = (clamped.y * height as f64)
            .floor()
            .clamp(0.0, height as f64) as usize;
        let y1 = ((clamped.y + clamped.height) * height as f64)
            .ceil()
            .clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let area = ((x1 - x0) * (y1 - y0)) as f64;
        for (inst_idx, mask) in instance_masks.iter().enumerate() {
            let mut mass = 0.0_f64;
            for y in y0..y1 {
                let row = y * width;
                for x in x0..x1 {
                    mass += f64::from(mask[row + x]) / 255.0;
                }
            }
            let overlap = mass / area;
            if overlap >= MIN_FACE_INSTANCE_OVERLAP {
                weights[(face_idx + 1) * (m + 1) + (inst_idx + 1)] = overlap;
            }
        }
    }

    // Hungarian algorithm minimizing `-weight`.
    let mut u = vec![0.0_f64; n + 1];
    let mut v = vec![0.0_f64; m + 1];
    let mut p = vec![0_usize; m + 1];
    let mut way = vec![0_usize; m + 1];

    for face in 1..=n {
        p[0] = face;
        let mut col = 0_usize;
        let mut mins = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[col] = true;
            let active = p[col];
            let mut delta = f64::INFINITY;
            let mut next = 0_usize;
            for j in 1..=m {
                if !used[j] {
                    let cost = -weights[active * (m + 1) + j] - u[active] - v[j];
                    if cost < mins[j] {
                        mins[j] = cost;
                        way[j] = col;
                    }
                    if mins[j] < delta {
                        delta = mins[j];
                        next = j;
                    }
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    mins[j] -= delta;
                }
            }
            col = next;
            if p[col] == 0 {
                break;
            }
        }
        loop {
            let prev = way[col];
            p[col] = p[prev];
            col = prev;
            if col == 0 {
                break;
            }
        }
    }

    let mut matches = Vec::new();
    for j in 1..=k {
        let face_one = p[j];
        if face_one != 0 {
            let overlap = weights[face_one * (m + 1) + j];
            if overlap >= MIN_FACE_INSTANCE_OVERLAP {
                matches.push(FaceInstanceMatch {
                    face_index: face_one - 1,
                    instance_index: j - 1,
                    face_probability_overlap: overlap,
                });
            }
        }
    }
    matches.sort_by_key(|entry| entry.face_index);
    Ok(matches)
}

fn cross_2d(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

/// Andrew's monotone chain convex hull in pixel space.
fn convex_hull(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut sorted: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    if sorted.len() < 3 {
        return Vec::new();
    }
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    let mut lower: Vec<(f64, f64)> = Vec::new();
    for &p in &sorted {
        while lower.len() >= 2 && cross_2d(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0
        {
            lower.pop();
        }
        lower.push(p);
    }

    let mut upper: Vec<(f64, f64)> = Vec::new();
    for &p in sorted.iter().rev() {
        while upper.len() >= 2 && cross_2d(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0
        {
            upper.pop();
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// Rasterize one or more normalized point groups as filled convex hulls into an
/// L8 mask (`255` inside, `0` outside).
pub fn rasterize_normalized_hulls_l8(
    point_groups: &[&[TextureNormalizedPoint]],
    width: usize,
    height: usize,
) -> Result<Vec<u8>, &'static str> {
    if width == 0 || height == 0 {
        return Err("hull raster dimensions must be non-zero");
    }
    let total = width
        .checked_mul(height)
        .ok_or("hull raster dimensions overflow")?;
    let mut mask = vec![0_u8; total];

    for group in point_groups {
        let pixel_points: Vec<(f64, f64)> = group
            .iter()
            .filter(|p| p.is_finite())
            .map(|p| (p.x * width as f64, p.y * height as f64))
            .collect();
        let hull = convex_hull(&pixel_points);
        if hull.len() < 3 {
            continue;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(x, y) in &hull {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let x0 = min_x.floor().clamp(0.0, width as f64) as usize;
        let x1 = max_x.ceil().clamp(0.0, width as f64) as usize;
        let y0 = min_y.floor().clamp(0.0, height as f64) as usize;
        let y1 = max_y.ceil().clamp(0.0, height as f64) as usize;

        for y in y0..y1 {
            let py = y as f64 + 0.5;
            for x in x0..x1 {
                let px = x as f64 + 0.5;
                let mut inside = true;
                for i in 0..hull.len() {
                    if cross_2d(hull[i], hull[(i + 1) % hull.len()], (px, py)) < 0.0 {
                        inside = false;
                        break;
                    }
                }
                if inside {
                    mask[y * width + x] = 255;
                }
            }
        }
    }

    Ok(mask)
}

/// Clean-room teeth protection mask derived from inner-lip landmarks (`40..=45`)
/// and local oral whiteness/low-chroma contrast in linear Display P3 space.
///
/// Used directly in the lightweight profile or as a fallback when an optional
/// Apache-2.0 SAM promptable refiner is not configured.
pub fn derive_clean_room_teeth_mask_l8(
    linear_p3_rgb: &[f32],
    width: usize,
    height: usize,
    faces: &[TextureFaceObservation],
) -> Result<Vec<u8>, &'static str> {
    if width == 0 || height == 0 {
        return Err("teeth mask dimensions must be non-zero");
    }
    let total = width
        .checked_mul(height)
        .ok_or("teeth mask dimensions overflow")?;
    let expected_rgb = total
        .checked_mul(3)
        .ok_or("teeth RGB buffer size overflows")?;
    if linear_p3_rgb.len() != expected_rgb {
        return Err("linear Display P3 buffer length does not match width * height * 3");
    }
    let mut out = vec![0_u8; total];
    for face in faces {
        let inner_lips = &face.landmarks_76[40..=45];
        let outer_lips = &face.landmarks_76[26..=39];
        // Require a minimally open mouth before classifying oral interior pixels.
        let mouth_height = inner_lips
            .iter()
            .map(|p| p.y)
            .fold(f64::NEG_INFINITY, f64::max)
            - inner_lips.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
        let mouth_width = outer_lips
            .iter()
            .map(|p| p.x)
            .fold(f64::NEG_INFINITY, f64::max)
            - outer_lips.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
        if mouth_width <= 1e-4 || mouth_height < mouth_width * 0.06 {
            continue;
        }
        let interior = rasterize_normalized_hulls_l8(&[inner_lips], width, height)?;
        let mut luma_sum = 0.0_f64;
        let mut count = 0_u64;
        for (idx, &m) in interior.iter().enumerate() {
            if m == 0 {
                continue;
            }
            let p = idx * 3;
            let luma = 0.299 * linear_p3_rgb[p]
                + 0.587 * linear_p3_rgb[p + 1]
                + 0.114 * linear_p3_rgb[p + 2];
            luma_sum += f64::from(luma);
            count += 1;
        }
        if count == 0 {
            continue;
        }
        let mean_luma = (luma_sum / count as f64) as f32;
        for (idx, &m) in interior.iter().enumerate() {
            if m == 0 {
                continue;
            }
            let p = idx * 3;
            let r = linear_p3_rgb[p].max(0.0);
            let g = linear_p3_rgb[p + 1].max(0.0);
            let b = linear_p3_rgb[p + 2].max(0.0);
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let max_c = r.max(g).max(b).max(1e-6);
            let min_c = r.min(g).min(b);
            // Teeth exhibit higher luminance and lower red-dominance than oral cavity/lips.
            let sat = (max_c - min_c) / max_c;
            let red_bias = (r - b) / max_c;
            if luma > mean_luma * 0.85 && luma > 0.06 && sat < 0.45 && red_bias < 0.35 {
                let score = ((luma / (mean_luma * 1.15).max(0.08)).min(1.0)
                    * (1.0 - sat / 0.55).clamp(0.0, 1.0))
                .clamp(0.0, 1.0);
                let byte = (score * 255.0).round() as u8;
                out[idx] = out[idx].max(byte);
            }
        }
    }
    Ok(out)
}

/// Build the version-3 `TextureStylePostProcessedPeopleData` dictionary entry
/// for one matched person, ready to pass to `apple_texture_property_list`.
pub fn build_texture_person_plist_value(
    face_id: u64,
    instance_reference_key: &str,
    face: &TextureFaceObservation,
    stats: &TexturePersonStats,
    analysis_width: u32,
    analysis_height: u32,
) -> AppleTextureValue {
    let rect_dict = |r: TextureNormalizedRect| {
        AppleTextureValue::Dictionary(BTreeMap::from([
            ("x".to_owned(), AppleTextureValue::Real(r.x)),
            ("y".to_owned(), AppleTextureValue::Real(r.y)),
            ("width".to_owned(), AppleTextureValue::Real(r.width)),
            ("height".to_owned(), AppleTextureValue::Real(r.height)),
        ]))
    };
    let color_array = |rgb: [f32; 3]| {
        AppleTextureValue::Array(vec![
            AppleTextureValue::Real(f64::from(rgb[0])),
            AppleTextureValue::Real(f64::from(rgb[1])),
            AppleTextureValue::Real(f64::from(rgb[2])),
        ])
    };
    let landmarks = face
        .landmarks_76
        .iter()
        .map(|point| {
            AppleTextureValue::Dictionary(BTreeMap::from([
                ("error".to_owned(), AppleTextureValue::Integer(0)),
                (
                    "point".to_owned(),
                    AppleTextureValue::Dictionary(BTreeMap::from([
                        ("x".to_owned(), AppleTextureValue::Real(point.x)),
                        ("y".to_owned(), AppleTextureValue::Real(point.y)),
                    ])),
                ),
            ]))
        })
        .collect();

    let mattify_dict = AppleTextureValue::Dictionary(BTreeMap::from([
        (
            "AverageFaceColor".to_owned(),
            color_array(stats.mattify.average_face_color),
        ),
        (
            "HighlightsToMaskRatio".to_owned(),
            AppleTextureValue::Real(f64::from(stats.mattify.highlights_to_mask_ratio)),
        ),
        (
            "SkipPerson".to_owned(),
            AppleTextureValue::Bool(stats.mattify.skip_person),
        ),
        ("faceID".to_owned(), AppleTextureValue::Integer(face_id)),
    ]));

    let skin_smooth_dict = AppleTextureValue::Dictionary(BTreeMap::from([
        (
            "SkinSmoothAverageFaceColour".to_owned(),
            color_array(stats.skin_smooth.average_face_colour),
        ),
        (
            "SkinSmoothFaceRoughness".to_owned(),
            AppleTextureValue::Real(f64::from(stats.skin_smooth.face_roughness)),
        ),
        (
            "SkinSmoothSkipPerson".to_owned(),
            AppleTextureValue::Bool(stats.skin_smooth.skip_person),
        ),
        ("faceID".to_owned(), AppleTextureValue::Integer(face_id)),
    ]));

    let under_eye_dict = AppleTextureValue::Dictionary(BTreeMap::from([
        (
            "LeftEyeAverageColor".to_owned(),
            color_array(stats.under_eye.left_eye_average_color),
        ),
        (
            "LeftEyeIsBiModal".to_owned(),
            AppleTextureValue::Bool(stats.under_eye.left_eye_is_bi_modal),
        ),
        (
            "LeftEyeLumaVariance".to_owned(),
            AppleTextureValue::Real(f64::from(stats.under_eye.left_eye_luma_variance)),
        ),
        (
            "RightEyeAverageColor".to_owned(),
            color_array(stats.under_eye.right_eye_average_color),
        ),
        (
            "RightEyeIsBiModal".to_owned(),
            AppleTextureValue::Bool(stats.under_eye.right_eye_is_bi_modal),
        ),
        (
            "RightEyeLumaVariance".to_owned(),
            AppleTextureValue::Real(f64::from(stats.under_eye.right_eye_luma_variance)),
        ),
        ("faceID".to_owned(), AppleTextureValue::Integer(face_id)),
    ]));

    let image_stats = AppleTextureValue::Dictionary(BTreeMap::from([
        ("Mattify".to_owned(), mattify_dict),
        ("SkinSmoothingStandalone".to_owned(), skin_smooth_dict),
        ("UnderEyeBrightening".to_owned(), under_eye_dict),
    ]));

    let roi = face.face_roi.clamped_unit();
    AppleTextureValue::Dictionary(BTreeMap::from([
        ("faceID".to_owned(), AppleTextureValue::Integer(face_id)),
        ("faceLandmarkType".to_owned(), AppleTextureValue::Integer(1)),
        (
            "faceLandmarks".to_owned(),
            AppleTextureValue::Array(landmarks),
        ),
        (
            "facePitch".to_owned(),
            AppleTextureValue::Real(face.pose.pitch),
        ),
        ("faceROI".to_owned(), rect_dict(roi)),
        (
            "faceROIAndLandmarksROIRelativeScalingROI".to_owned(),
            AppleTextureValue::Dictionary(BTreeMap::from([
                ("x".to_owned(), AppleTextureValue::Integer(0)),
                ("y".to_owned(), AppleTextureValue::Integer(0)),
                (
                    "width".to_owned(),
                    AppleTextureValue::Integer(u64::from(analysis_width)),
                ),
                (
                    "height".to_owned(),
                    AppleTextureValue::Integer(u64::from(analysis_height)),
                ),
            ])),
        ),
        (
            "faceRoll".to_owned(),
            AppleTextureValue::Real(face.pose.roll),
        ),
        ("faceSkinROI".to_owned(), rect_dict(roi)),
        ("faceUnitOfAngle".to_owned(), AppleTextureValue::Integer(0)),
        ("faceYaw".to_owned(), AppleTextureValue::Real(face.pose.yaw)),
        ("imageStats".to_owned(), image_stats),
        (
            "instanceMaskReferenceKey".to_owned(),
            AppleTextureValue::String(instance_reference_key.to_owned()),
        ),
        (
            "instanceROI".to_owned(),
            rect_dict(TextureNormalizedRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_texture::apple_texture_property_list;

    fn synthetic_face() -> TextureFaceObservation {
        let mut lm = [TextureNormalizedPoint::new(0.5, 0.5); 76];
        // Right eye (viewer left) around (0.42, 0.44)
        let re = [
            (0.38, 0.44),
            (0.45, 0.44),
            (0.40, 0.45),
            (0.43, 0.45),
            (0.40, 0.43),
            (0.43, 0.43),
            (0.415, 0.44),
        ];
        for (i, (x, y)) in re.into_iter().enumerate() {
            lm[i] = TextureNormalizedPoint::new(x, y);
        }
        // Left eye (viewer right) around (0.58, 0.44)
        let le = [
            (0.62, 0.44),
            (0.55, 0.44),
            (0.60, 0.45),
            (0.57, 0.45),
            (0.60, 0.43),
            (0.57, 0.43),
            (0.585, 0.44),
        ];
        for (i, (x, y)) in le.into_iter().enumerate() {
            lm[7 + i] = TextureNormalizedPoint::new(x, y);
        }
        // Brows
        for i in 0..6 {
            lm[14 + i] = TextureNormalizedPoint::new(0.37 + i as f64 * 0.016, 0.40);
            lm[20 + i] = TextureNormalizedPoint::new(0.63 - i as f64 * 0.016, 0.40);
        }
        // Outer & inner lips
        for i in 0..14 {
            let angle = std::f64::consts::TAU * (i as f64 / 14.0);
            lm[26 + i] =
                TextureNormalizedPoint::new(0.50 + 0.04 * angle.cos(), 0.58 + 0.018 * angle.sin());
        }
        for i in 0..6 {
            let angle = std::f64::consts::TAU * (i as f64 / 6.0);
            lm[40 + i] =
                TextureNormalizedPoint::new(0.50 + 0.025 * angle.cos(), 0.58 + 0.01 * angle.sin());
        }
        // Nose
        lm[46] = TextureNormalizedPoint::new(0.50, 0.43);
        lm[47] = TextureNormalizedPoint::new(0.50, 0.47);
        for (offset, slot) in lm[48..=58].iter_mut().enumerate() {
            *slot = TextureNormalizedPoint::new(0.50, 0.48 + offset as f64 * 0.005);
        }
        // Jaw contour: 59 right temple -> 67 chin -> 75 left temple
        for i in 0..17 {
            let t = i as f64 / 16.0;
            let angle = std::f64::consts::PI * t;
            lm[59 + i] =
                TextureNormalizedPoint::new(0.50 + 0.14 * angle.cos(), 0.44 + 0.22 * angle.sin());
        }
        TextureFaceObservation {
            face_roi: TextureNormalizedRect {
                x: 0.35,
                y: 0.34,
                width: 0.30,
                height: 0.34,
            },
            confidence: 0.88,
            pose: TextureFacePoseDegrees {
                pitch: 4.5,
                yaw: -8.0,
                roll: 1.25,
            },
            landmarks_76: lm,
        }
    }

    #[test]
    fn analytical_surfaces_are_bounded_smooth_and_zero_outside() {
        assert_eq!(analytical_cheek_attenuation(-0.1, 0.5), 0.0);
        assert_eq!(analytical_cheek_attenuation(1.1, 0.5), 0.0);
        assert!(analytical_cheek_attenuation(0.5, 0.46) > 0.95);
        assert!(analytical_cheek_attenuation(0.02, 0.02) < 0.05);

        assert_eq!(analytical_under_eye_crescent(-0.1, 0.5), 0.0);
        assert_eq!(analytical_under_eye_crescent(0.5, 0.05), 0.0);
        assert!(analytical_under_eye_crescent(0.5, 0.52) > 0.9);
        assert!(analytical_under_eye_crescent(0.01, 0.99) < 0.05);
    }

    #[test]
    fn uniform_and_specular_faces_produce_expected_three_group_stats_and_valid_plist() {
        let (w, h) = (128, 128);
        let face = synthetic_face();
        let mut rgb = vec![0.0_f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 3;
                // Add slight vertical gradient so 60%..95% quantile selection is non-empty.
                let ramp = 0.20 + 0.20 * (y as f32 / h as f32);
                rgb[idx] = ramp * 1.1;
                rgb[idx + 1] = ramp * 0.9;
                rgb[idx + 2] = ramp * 0.7;
            }
        }
        let full = vec![255_u8; w * h];
        let zero = vec![0_u8; w * h];
        let masks = TextureMaskSet {
            width: w,
            height: h,
            face_skin: &full,
            skin: &full,
            person_instance: &full,
            hair: &zero,
            nose: &zero,
            lips: &zero,
            glasses: &zero,
            ears: &zero,
            tattoos: &zero,
        };

        let stats = compute_texture_person_stats(&rgb, &masks, &face).unwrap();
        assert!(!stats.mattify.skip_person);
        assert!(stats.mattify.average_face_color[0] > stats.mattify.average_face_color[1]);
        assert!(stats.mattify.average_face_color[1] > stats.mattify.average_face_color[2]);
        assert_eq!(stats.mattify.highlights_to_mask_ratio, 0.0);
        assert!(stats.under_eye.right_eye_average_color[0] > 0.2);
        assert!(stats.under_eye.left_eye_average_color[0] > 0.2);
        assert!(stats.skin_smooth.face_roughness >= MIN_SKIN_ROUGHNESS);
        assert!(stats.skin_smooth.average_face_colour[0] > 0.2);

        let plist_person = build_texture_person_plist_value(
            1,
            "DerivedPortableInstance1",
            &face,
            &stats,
            128,
            128,
        );
        let serialized = apple_texture_property_list(&[plist_person]).unwrap();
        assert!(serialized.starts_with(b"bplist00"));

        // Specular highlight ratio approaches 1.0 on clipped highlights.
        let bright = vec![1.2_f32; w * h * 3];
        let bright_stats = compute_mattify_stats(&bright, &masks, &face).unwrap();
        assert!(bright_stats.highlights_to_mask_ratio > 0.99);
    }

    #[test]
    fn bimodal_otsu_detector_distinguishes_unimodal_and_bimodal_histograms() {
        let unimodal = [0, 0, 5, 20, 60, 120, 60, 20, 5, 0, 0, 0, 0, 0, 0, 0];
        let u_total: u64 = unimodal.iter().map(|&v| u64::from(v)).sum();
        assert!(!detect_bimodal_16_bin_histogram(&unimodal, u_total));

        let bimodal = [0, 80, 90, 20, 2, 1, 2, 20, 85, 95, 10, 0, 0, 0, 0, 0];
        let b_total: u64 = bimodal.iter().map(|&v| u64::from(v)).sum();
        assert!(detect_bimodal_16_bin_histogram(&bimodal, b_total));
    }

    #[test]
    fn bipartite_matching_solves_global_optimum_and_rejects_low_overlap() {
        let (w, h) = (100, 100);
        let mut inst0 = vec![0_u8; w * h];
        let mut inst1 = vec![0_u8; w * h];
        // Instance 0 covers both face 0 (full) and face 1 (half).
        // Instance 1 covers only face 0 (80%).
        // Global optimum assigns face 0 -> inst 1 (0.80) and face 1 -> inst 0 (0.50) = 1.30,
        // beating greedy face 0 -> inst 0 (1.00) + face 1 unmatched = 1.00!
        for y in 0..50 {
            for x in 0..50 {
                inst0[y * w + x] = 255;
                if x < 40 {
                    inst1[y * w + x] = 255;
                }
            }
            for x in 50..75 {
                inst0[y * w + x] = 255;
            }
        }
        let faces = [
            TextureNormalizedRect {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            },
            TextureNormalizedRect {
                x: 0.5,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            },
            TextureNormalizedRect {
                x: 0.5,
                y: 0.5,
                width: 0.5,
                height: 0.5,
            },
        ];
        let matched = match_faces_to_person_instances(&faces, &[&inst0, &inst1], w, h).unwrap();
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].face_index, 0);
        assert_eq!(matched[0].instance_index, 1);
        assert_eq!(matched[1].face_index, 1);
        assert_eq!(matched[1].instance_index, 0);
    }

    #[test]
    fn hull_rasterizer_and_clean_room_teeth_mask_behave_deterministically() {
        let triangle = [
            TextureNormalizedPoint::new(0.2, 0.2),
            TextureNormalizedPoint::new(0.8, 0.2),
            TextureNormalizedPoint::new(0.5, 0.8),
        ];
        let mask = rasterize_normalized_hulls_l8(&[&triangle], 64, 64).unwrap();
        assert_eq!(mask[24 * 64 + 32], 255);
        assert_eq!(mask[2 * 64 + 2], 0);

        let face = synthetic_face();
        let (w, h) = (128, 128);
        let mut rgb = vec![0.10_f32; w * h * 3];
        // Make upper-mid oral pixels bright neutral white (teeth).
        for y in 72..76 {
            for x in 61..67 {
                let p = (y * w + x) * 3;
                rgb[p] = 0.72;
                rgb[p + 1] = 0.71;
                rgb[p + 2] = 0.68;
            }
        }
        let teeth = derive_clean_room_teeth_mask_l8(&rgb, w, h, &[face]).unwrap();
        assert!(teeth.iter().any(|&v| v > 128));
    }
}
