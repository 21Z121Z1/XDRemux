//! Deterministic image preprocessing and tensor postprocessing utilities for
//! cross-platform ONNX Runtime execution in upright display coordinates.

/// Resize upright RGB8 (`src_w * src_h * 3`) into a normalized NCHW or NHWC
/// float32 tensor `(1, 3, dst_h, dst_w)` or `(1, dst_h, dst_w, 3)` using
/// bilinear sampling and `(pixel / 255.0 - mean) / std`.
#[allow(clippy::too_many_arguments)]
pub fn rgb8_to_tensor_f32(
    rgb8: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    mean: [f32; 3],
    std: [f32; 3],
    nhwc: bool,
) -> Result<Vec<f32>, String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("tensor resize dimensions must be non-zero".to_owned());
    }
    let expected = src_w
        .checked_mul(src_h)
        .and_then(|p| p.checked_mul(3))
        .ok_or_else(|| "source RGB8 dimensions overflow".to_owned())?;
    if rgb8.len() != expected {
        return Err(format!(
            "RGB8 buffer has {} bytes; expected {expected}",
            rgb8.len()
        ));
    }
    let plane = dst_w
        .checked_mul(dst_h)
        .ok_or_else(|| "destination tensor dimensions overflow".to_owned())?;
    let mut out = vec![0.0_f32; plane * 3];

    for dy in 0..dst_h {
        let sy =
            ((dy as f32 + 0.5) * src_h as f32 / dst_h as f32 - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - y0 as f32;
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / dst_w as f32 - 0.5)
                .clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - x0 as f32;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let i00 = (y0 * src_w + x0) * 3;
            let i10 = (y0 * src_w + x1) * 3;
            let i01 = (y1 * src_w + x0) * 3;
            let i11 = (y1 * src_w + x1) * 3;

            for c in 0..3 {
                let sample = (f32::from(rgb8[i00 + c]) * w00
                    + f32::from(rgb8[i10 + c]) * w10
                    + f32::from(rgb8[i01 + c]) * w01
                    + f32::from(rgb8[i11 + c]) * w11)
                    / 255.0;
                let normalized = (sample - mean[c]) / std[c];
                if nhwc {
                    out[(dy * dst_w + dx) * 3 + c] = normalized;
                } else {
                    out[c * plane + dy * dst_w + dx] = normalized;
                }
            }
        }
    }
    Ok(out)
}

/// Crop a normalized `[x, y, w, h]` region from an upright RGB8 image with
/// clamped boundaries and resize to `(dst_w, dst_h)` RGB8.
pub fn crop_and_resize_rgb8(
    rgb8: &[u8],
    src_w: usize,
    src_h: usize,
    roi_xywh: [f64; 4],
    dst_w: usize,
    dst_h: usize,
) -> Result<(Vec<u8>, [f64; 4]), String> {
    let x0 = roi_xywh[0].clamp(0.0, 1.0);
    let y0 = roi_xywh[1].clamp(0.0, 1.0);
    let x1 = (roi_xywh[0] + roi_xywh[2]).clamp(x0 + 1e-4, 1.0);
    let y1 = (roi_xywh[1] + roi_xywh[3]).clamp(y0 + 1e-4, 1.0);
    let rw = x1 - x0;
    let rh = y1 - y0;

    let mut out = vec![0_u8; dst_w * dst_h * 3];
    for dy in 0..dst_h {
        let v = y0 + ((dy as f64 + 0.5) / dst_h as f64) * rh;
        let sy = (v * src_h as f64 - 0.5).clamp(0.0, (src_h - 1) as f64);
        let sy0 = sy.floor() as usize;
        let sy1 = (sy0 + 1).min(src_h - 1);
        let fy = (sy - sy0 as f64) as f32;
        for dx in 0..dst_w {
            let u = x0 + ((dx as f64 + 0.5) / dst_w as f64) * rw;
            let sx = (u * src_w as f64 - 0.5).clamp(0.0, (src_w - 1) as f64);
            let sx0 = sx.floor() as usize;
            let sx1 = (sx0 + 1).min(src_w - 1);
            let fx = (sx - sx0 as f64) as f32;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let i00 = (sy0 * src_w + sx0) * 3;
            let i10 = (sy0 * src_w + sx1) * 3;
            let i01 = (sy1 * src_w + sx0) * 3;
            let i11 = (sy1 * src_w + sx1) * 3;
            let dst = (dy * dst_w + dx) * 3;
            for c in 0..3 {
                let v = f32::from(rgb8[i00 + c]) * w00
                    + f32::from(rgb8[i10 + c]) * w10
                    + f32::from(rgb8[i01 + c]) * w01
                    + f32::from(rgb8[i11 + c]) * w11;
                out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok((out, [x0, y0, rw, rh]))
}

/// Bilinearly resize a finite single-channel float32 plane to `(dst_w, dst_h)`.
pub fn resize_f32_plane(
    plane: &[f32],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Result<Vec<f32>, String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("f32 plane resize dimensions must be non-zero".to_owned());
    }
    if plane.len() != src_w * src_h {
        return Err(format!(
            "f32 plane length {} does not match {src_w}x{src_h}",
            plane.len()
        ));
    }
    if plane.iter().any(|v| !v.is_finite()) {
        return Err("model output tensor contains NaN or Inf".to_owned());
    }
    if src_w == dst_w && src_h == dst_h {
        return Ok(plane.to_vec());
    }
    let mut out = vec![0.0_f32; dst_w * dst_h];
    for dy in 0..dst_h {
        let sy =
            ((dy as f32 + 0.5) * src_h as f32 / dst_h as f32 - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - y0 as f32;
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / dst_w as f32 - 0.5)
                .clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - x0 as f32;

            let top = plane[y0 * src_w + x0] * (1.0 - fx) + plane[y0 * src_w + x1] * fx;
            let bot = plane[y1 * src_w + x0] * (1.0 - fx) + plane[y1 * src_w + x1] * fx;
            out[dy * dst_w + dx] = top * (1.0 - fy) + bot * fy;
        }
    }
    Ok(out)
}

/// Quantize a probability plane in `[0, 1]` to L8 bytes.
pub fn prob_plane_to_l8(plane: &[f32]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(plane.len());
    for &v in plane {
        if !v.is_finite() {
            return Err("probability plane contains NaN or Inf".to_owned());
        }
        out.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    Ok(out)
}

/// Apply sigmoid element-wise when a model outputs raw logits outside `[0, 1]`.
pub fn normalize_mask_logits_if_needed(values: &mut [f32]) -> Result<(), String> {
    let mut min_v = f32::INFINITY;
    let mut max_v = f32::NEG_INFINITY;
    for &v in values.iter() {
        if !v.is_finite() {
            return Err("mask tensor contains NaN or Inf".to_owned());
        }
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    if min_v < -0.05 || max_v > 1.05 {
        for v in values.iter_mut() {
            *v = 1.0 / (1.0 + (-*v).exp());
        }
    } else {
        for v in values.iter_mut() {
            *v = v.clamp(0.0, 1.0);
        }
    }
    Ok(())
}

/// Estimate signed Euler head pose `(pitch, yaw, roll)` in degrees from 76-point
/// facial landmarks when a dedicated 6DRepNet head-pose ONNX model is not present.
pub fn estimate_pose_from_landmarks_76(
    lm: &[xdremux_engine::TextureNormalizedPoint; 76],
) -> (f64, f64, f64) {
    let left_eye = lm[6];
    let right_eye = lm[13];
    let nose_tip = lm[52];
    let temple_right = lm[59];
    let temple_left = lm[75];
    let chin = lm[67];

    // Roll from inter-ocular slope.
    let dx = right_eye.x - left_eye.x;
    let dy = right_eye.y - left_eye.y;
    let roll = dy.atan2(dx).to_degrees().clamp(-90.0, 90.0);

    // Yaw from horizontal asymmetry of nose tip between temples.
    let face_w = (temple_right.x - temple_left.x).abs().max(1e-4);
    let mid_x = 0.5 * (temple_right.x + temple_left.x);
    let yaw = (((nose_tip.x - mid_x) / (0.5 * face_w)).clamp(-1.0, 1.0) * 60.0).clamp(-90.0, 90.0);

    // Pitch from vertical nose position relative to eye-line -> chin span.
    let eye_y = 0.5 * (left_eye.y + right_eye.y);
    let eye_to_chin = (chin.y - eye_y).abs().max(1e-4);
    let ratio = ((nose_tip.y - eye_y) / eye_to_chin).clamp(0.0, 1.0);
    // Neutral frontal ratio is ~0.46; lower -> looking up, higher -> looking down.
    let pitch = ((0.46 - ratio) * 90.0).clamp(-60.0, 60.0);

    (pitch, yaw, roll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb8_tensor_resize_and_f32_resize_validate_and_preserve_constants() {
        let rgb = vec![128_u8; 8 * 6 * 3];
        let tensor = rgb8_to_tensor_f32(&rgb, 8, 6, 4, 4, [0.5; 3], [0.5; 3], false).unwrap();
        assert_eq!(tensor.len(), 3 * 4 * 4);
        assert!(tensor
            .iter()
            .all(|&v| (v - (128.0 / 255.0 - 0.5) / 0.5).abs() < 1e-4));

        assert!(resize_f32_plane(&[f32::NAN; 4], 2, 2, 4, 4).is_err());
        let ok = resize_f32_plane(&[0.25, 0.75, 0.25, 0.75], 2, 2, 4, 2).unwrap();
        let l8 = prob_plane_to_l8(&ok).unwrap();
        assert_eq!(l8.len(), 8);
    }
}
