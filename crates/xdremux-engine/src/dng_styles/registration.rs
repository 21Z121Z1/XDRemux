use super::{luma, quantile, Result, Rgb, HEIGHT, PIXELS, WIDTH};
use crate::apple_photographic_styles::solve_linear_system;

// Separable Gaussian with half-sample symmetric boundaries.
pub(super) fn blur(data: &[f32], sigma: usize) -> Vec<f32> {
    let radius = (sigma * 4) as isize;
    let mut kernel: Vec<_> = (-radius..=radius)
        .map(|x| (-0.5 * (x as f32 / sigma as f32).powi(2)).exp())
        .collect();
    let total = kernel.iter().sum::<f32>();
    kernel.iter_mut().for_each(|x| *x /= total);
    let pass = |input: &[f32], w: usize, h: usize| {
        let mut out = vec![0.; w * h];
        let pad = radius as usize;
        let mut row = Vec::with_capacity(w + pad * 2);
        for (y, src) in input.chunks_exact(w).enumerate() {
            row.clear();
            row.extend(src[..pad].iter().rev());
            row.extend_from_slice(src);
            row.extend(src[w - pad..].iter().rev());
            for (x, values) in row.windows(kernel.len()).enumerate() {
                out[x * h + y] = values.iter().zip(&kernel).map(|(v, k)| v * k).sum();
            }
        }
        out
    };
    pass(&pass(data, WIDTH, HEIGHT), HEIGHT, WIDTH)
}

fn edges(image: &[Rgb]) -> Vec<f32> {
    let log: Vec<_> = image.iter().map(|&p| luma(p).max(1e-6).log2()).collect();
    blur(&log, 1)
        .into_iter()
        .zip(blur(&log, 5))
        .map(|(a, b)| a - b)
        .collect()
}

fn correlation(pairs: impl Iterator<Item = (f32, f32)>) -> (f64, f64) {
    let (mut n, mut x, mut y, mut xx, mut yy, mut xy) = (0., 0., 0., 0., 0., 0.);
    for (a, b) in pairs {
        let (a, b) = (a as f64, b as f64);
        n += 1.;
        x += a;
        y += b;
        xx += a * a;
        yy += b * b;
        xy += a * b;
    }
    let var = xx - x * x / n;
    (
        (xy - x * y / n) / (var * (yy - y * y / n)).max(1e-18).sqrt(),
        (var / n).sqrt(),
    )
}

fn patch(a: &[f32], b: &[f32], x: usize, y: usize) -> Option<[f64; 2]> {
    const R: usize = 8;
    let mut scores = [[0.; 2 * R + 1]; 2 * R + 1];
    let (mut peak, mut bx, mut by) = (-1., 0, 0);
    for (dy, row) in scores.iter_mut().enumerate() {
        for (dx, score) in row.iter_mut().enumerate() {
            let (value, texture) = correlation((y - 54..y + 54).step_by(2).flat_map(|j| {
                (x - 54..x + 54)
                    .step_by(2)
                    .map(move |i| (a[j * WIDTH + i], b[(j + dy - R) * WIDTH + i + dx - R]))
            }));
            if texture < 0.075 {
                return None;
            }
            *score = value;
            if value > peak {
                peak = value;
                bx = dx;
                by = dy;
            }
        }
    }
    if peak < 0.38 || bx == 0 || bx == 2 * R || by == 0 || by == 2 * R {
        return None;
    }
    for (j, row) in scores.iter().enumerate() {
        if row
            .iter()
            .enumerate()
            .any(|(i, &v)| (i.abs_diff(bx) > 5 || j.abs_diff(by) > 5) && peak - v < 0.035)
        {
            return None;
        }
    }
    let refine = |left: f64, right: f64| {
        let d = left + right - 2. * peak;
        if d < 0. {
            (0.5 * (left - right) / d).clamp(-0.5, 0.5)
        } else {
            0.
        }
    };
    Some([
        bx as f64 - R as f64 + refine(scores[by][bx - 1], scores[by][bx + 1]),
        by as f64 - R as f64 + refine(scores[by - 1][bx], scores[by + 1][bx]),
    ])
}

pub(super) struct Alignment {
    dx: Vec<f64>,
    dy: Vec<f64>,
}
impl Alignment {
    pub(super) fn measure(reference: &[Rgb], jpeg: &[Rgb]) -> Result<Self> {
        let a = edges(reference);
        let b = edges(jpeg);
        let mut pairs = Vec::new();
        for (j, y) in [97, 270, 442].into_iter().enumerate() {
            for (i, x) in [129, 360, 590].into_iter().enumerate() {
                if let Some(offset) = patch(&a, &b, x, y) {
                    pairs.push(([x as f64, y as f64, 1.], offset, (i + j) % 2 == 0));
                }
            }
        }
        let train = pairs.iter().filter(|p| p.2).count();
        if train < 3 || pairs.len() < 5 || train == pairs.len() {
            return Err("insufficient reliable RAW/JPEG registration patches".into());
        }
        let solve = |axis: usize| -> Result<Vec<f64>> {
            let mut offsets: Vec<_> = pairs.iter().map(|p| p.1[axis] as f32).collect();
            if quantile(&mut offsets, 1.) - quantile(&mut offsets, 0.) > 2.25
                || quantile(&mut offsets, 0.5).abs() > 1.7
            {
                return Err("RAW/JPEG crop or distortion mismatch".into());
            }
            let mut m = [0.; 9];
            let mut r = [0.; 3];
            for (v, d, _) in pairs.iter().filter(|p| p.2) {
                for i in 0..3 {
                    r[i] += v[i] * d[axis];
                    for j in 0..3 {
                        m[3 * i + j] += v[i] * v[j];
                    }
                }
            }
            solve_linear_system(&m, &r).map_err(super::err)
        };
        let dx = solve(0)?;
        let dy = solve(1)?;
        for (p, d, _) in pairs.iter().filter(|p| !p.2) {
            let error = |v: &[f64], i: usize| p[0] * v[0] + p[1] * v[1] + v[2] - d[i];
            // One pixel on the 640x480 registration reference.
            if error(&dx, 0).hypot(error(&dy, 1)) > 1.125 {
                return Err("RAW/JPEG held-out registration error exceeds one pixel".into());
            }
        }
        Ok(Self { dx, dy })
    }

    pub(super) fn warp(&self, image: &[Rgb]) -> Vec<Rgb> {
        let a = 1. + self.dx[0];
        let b = self.dx[1];
        let c = self.dy[0];
        let d = 1. + self.dy[1];
        let det = a * d - b * c;
        (0..PIXELS)
            .map(|i| {
                let x = (i % WIDTH) as f64 - self.dx[2];
                let y = (i / WIDTH) as f64 - self.dy[2];
                bilinear(
                    image,
                    WIDTH,
                    HEIGHT,
                    ((d * x - b * y) / det) as f32,
                    ((a * y - c * x) / det) as f32,
                )
            })
            .collect()
    }
}

pub(super) fn bilinear(image: &[Rgb], w: usize, h: usize, x: f32, y: f32) -> Rgb {
    let x = x.clamp(0., (w - 1) as f32);
    let y = y.clamp(0., (h - 1) as f32);
    let i = x as usize;
    let j = y as usize;
    let horizontal = |row: usize, k: usize| {
        let a = image[row * w + i][k];
        let b = image[row * w + (i + 1).min(w - 1)][k];
        a + (b - a) * x.fract()
    };
    std::array::from_fn(|k| {
        let a = horizontal(j, k);
        a + (horizontal((j + 1).min(h - 1), k) - a) * y.fract()
    })
}

pub(super) fn calibrate(raw9: &[Rgb], reference: &[Rgb]) -> Result<f32> {
    let a = edges(raw9);
    let b = edges(reference);
    let ncc = correlation((12..HEIGHT - 12).flat_map(|y| {
        let span = y * WIDTH + 12..(y + 1) * WIDTH - 12;
        a[span.clone()].iter().copied().zip(b[span].iter().copied())
    }))
    .0;
    if ncc < 0.7 {
        return Err(format!(
            "RAW 9 geometry disagrees with LibRaw (NCC {ncc:.3})"
        ));
    }
    let mut lum: Vec<_> = reference.iter().copied().map(luma).collect();
    let low = quantile(&mut lum, 0.30).max(0.001);
    let high = quantile(&mut lum, 0.90);
    let mut ev = [Vec::new(), Vec::new()];
    for (i, (&p, &q)) in raw9.iter().zip(reference).enumerate() {
        let (s, t) = (luma(p), luma(q));
        if t > low && t < high && s > 0.0001 {
            ev[(i % WIDTH / 36 + i / WIDTH / 36) % 2].push((t / s).log2());
        }
    }
    if ev.iter().any(|v| v.is_empty()) {
        return Err("no RAW 9 calibration midtones".into());
    }
    let gain = quantile(&mut ev[0], 0.5);
    let error = ev[1].iter().map(|x| (x - gain).abs()).sum::<f32>() / ev[1].len() as f32;
    if !error.is_finite() || error > 0.45 {
        return Err(format!("RAW 9 calibration failed ({error:.3} EV)"));
    }
    Ok(gain.exp2())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_recovers_a_shift_and_rejects_an_unrelated_patch() {
        let mut state = 193_u32;
        let mut sample = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state as f32 / u32::MAX as f32
        };
        let reference: Vec<_> = (0..PIXELS).map(|_| sample()).collect();
        let mut shifted = reference.clone();
        shifted.rotate_right(WIDTH + 1);
        let d = patch(&reference, &shifted, 360, 270).unwrap();
        assert!((d[0] - 1.).abs() < 0.05 && (d[1] - 1.).abs() < 0.05);
        let other: Vec<_> = (0..PIXELS).map(|_| sample()).collect();
        assert!(patch(&reference, &other, 360, 270).is_none());
        assert!(patch(&vec![0.; PIXELS], &shifted, 360, 270).is_none());
    }
}
