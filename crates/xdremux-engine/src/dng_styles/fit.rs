use super::{
    err, finite, luma, quantile,
    registration::{self, blur, Alignment},
    Result, Rgb, HEIGHT, LEARN_HEIGHT, LEARN_WIDTH, PIXELS, SHARE, WIDTH,
};
use crate::{
    apple_log_decode, apple_log_encode, apple_style_apply_global_tone_curve,
    apple_style_identity_data, apple_style_monotonic_global_tone_curve, validate_apple_style_data,
    AppleStyleGlobalToneCurve,
};
use xdremux_format::f16;

// The DNG recipe uses the camera curve below 1% linear, including the
// negative toe. The existing Styles producer uses only the exponential branch.
const TOE: f64 = 0.056_410_88;
const SLOPE: f64 = 47.287_112_36;
fn encode_guide(value: f64) -> f64 {
    if value < 0.01 {
        SLOPE * (value + TOE).max(0.).powi(2)
    } else {
        apple_log_encode(value)
    }
}

fn decode_guide(code: f64) -> f64 {
    if code < encode_guide(0.01) {
        (code.max(0.) / SLOPE).sqrt() - TOE
    } else {
        apple_log_decode(code)
    }
}

fn train(i: usize) -> bool {
    (i % WIDTH / 48 + i / WIDTH / 48).is_multiple_of(2)
}
fn min(v: Rgb) -> f32 {
    v[0].min(v[1]).min(v[2])
}
fn max(v: Rgb) -> f32 {
    v[0].max(v[1]).max(v[2])
}

fn scene_scale(raw: &[Rgb], base: &[Rgb], hdr: &[Rgb], calibration: f32) -> Result<f32> {
    let mut neutral = Vec::new();
    let mut all = Vec::new();
    for (i, &b) in base.iter().enumerate().filter(|(i, _)| train(*i)) {
        let (y, s, r) = (luma(raw[i]) * calibration, luma(b), luma(hdr[i]));
        if s > 0.03 && s < 0.58 && y > 0.0005 && r > 0.03 {
            let v = (r / y).log2();
            all.push(v);
            if s > 0.045 && s < 0.46 && y > 0.001 && r > 0.04 && (max(b) - min(b)) < 0.55 * s {
                neutral.push(v);
            }
        }
    }
    if all.len() < 256 {
        return Err("insufficient RAW/HDR midtones".into());
    }
    let samples = if neutral.len() >= 2000 {
        &mut neutral
    } else {
        &mut all
    };
    Ok(calibration * quantile(samples, 0.5).exp2())
}

fn match_profile(base: &[Rgb], target: &mut [Rgb]) -> Result<()> {
    let mut ev = Vec::new();
    let mut wb: [Vec<f32>; 3] = Default::default();
    for (i, (&b, &t)) in base.iter().zip(target.iter()).enumerate() {
        let (s, y) = (luma(b), luma(t));
        if !train(i)
            || s <= 0.04
            || s >= 0.65
            || y <= 0.04
            || y >= 0.65
            || min(b) <= 0.01
            || min(t) <= 0.01
        {
            continue;
        }
        ev.push((s / y).log2());
        if max(b) - min(b) < 0.30 * s && max(t) - min(t) < 0.30 * y {
            for c in 0..3 {
                wb[c].push((b[c] / t[c]).log2())
            }
        }
    }
    if ev.len() < 256 {
        return Err("insufficient JPEG/profile midtones".into());
    }
    let exposure = quantile(&mut ev, 0.5);
    let color = if wb[0].len() > 500 {
        wb.map(|mut values| quantile(&mut values, 0.5))
    } else {
        [0.; 3]
    };
    let scale = color.map(|v| (exposure + (v - luma(color)).clamp(-0.5, 0.5)).exp2());
    for t in target {
        for c in 0..3 {
            t[c] = (t[c] * scale[c]).clamp(0., 1.)
        }
    }
    Ok(())
}

// Keep the camera's fine texture. Only the locally supported low-frequency
// log ratio contributes, with independent exposure and chroma limits.
fn bounded_target(base: &[Rgb], matched: &[Rgb]) -> Result<Vec<Rgb>> {
    let usable = |p: Rgb| luma(p) > 0.025 && luma(p) < 0.70 && min(p) > 0.004 && max(p) < 0.93;
    let mask: Vec<_> = base
        .iter()
        .zip(matched)
        .map(|(&b, &t)| if usable(b) && usable(t) { 1. } else { 0. })
        .collect();
    if !mask.contains(&1.) {
        return Err("no supported profile correction".into());
    }
    let support = blur(&mask, 8);
    let ratios: [Vec<f32>; 3] = std::array::from_fn(|c| {
        let values: Vec<_> = (0..PIXELS)
            .map(|i| {
                if mask[i] == 0. {
                    0.
                } else {
                    (matched[i][c] / base[i][c]).log2()
                }
            })
            .collect();
        blur(&values, 8)
    });
    Ok(base
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            let local = std::array::from_fn(|c| ratios[c][i] / support[i].max(0.04));
            let y = luma(local);
            let weight = ((support[i] - 0.25) / 0.60).clamp(0., 1.)
                * ((luma(b) - 0.015) / 0.05).clamp(0., 1.)
                * ((0.86 - max(b)) / 0.18).clamp(0., 1.);
            std::array::from_fn(|c| {
                let change =
                    (0.35 * y).clamp(-0.16, 0.16) + (0.35 * (local[c] - y)).clamp(-0.07, 0.07);
                (b[c] * (weight * change).exp2()).min(1.)
            })
        })
        .collect())
}

pub struct GuideFit {
    pub pair: LearnedPair,
    pub baseline: f32,
    pub range: [f32; 2],
    pub thumbnail: Vec<u16>,
    pub linear_luma: Vec<f32>,
}

pub struct LearnedPair {
    pub source: Vec<Rgb>,
    pub target: Vec<Rgb>,
    pub residual_target: Vec<Rgb>,
}

pub fn fit_guides(
    raw9: &[Rgb],
    reference: &[Rgb],
    target: &[Rgb],
    base: &[Rgb],
    hdr: &[Rgb],
) -> Result<GuideFit> {
    if [raw9, reference, target, base, hdr]
        .iter()
        .any(|v| !finite(v, PIXELS))
    {
        return Err("invalid DNG guide geometry or samples".into());
    }
    let calibration = registration::calibrate(raw9, reference)?;
    fit_scene(raw9, calibration, reference, target, base, hdr)
}

pub(super) fn fit_profile(
    reference: &[Rgb],
    target: &[Rgb],
    base: &[Rgb],
    hdr: &[Rgb],
) -> Result<GuideFit> {
    if [reference, target, base, hdr]
        .iter()
        .any(|v| !finite(v, PIXELS))
    {
        return Err("invalid DNG profile guide geometry or samples".into());
    }
    fit_scene(reference, 1., reference, target, base, hdr)
}

fn fit_scene(
    scene_guide: &[Rgb],
    calibration: f32,
    reference: &[Rgb],
    target: &[Rgb],
    base: &[Rgb],
    hdr: &[Rgb],
) -> Result<GuideFit> {
    let transform = Alignment::measure(reference, base)?;
    let raw = transform.warp(scene_guide);
    let mut matched = transform.warp(target);
    for sample in matched.as_flattened_mut() {
        *sample = sample.clamp(0., 1.);
    }
    match_profile(base, &mut matched)?;
    let bounded = bounded_target(base, &matched)?;
    let gain = scene_scale(&raw, base, hdr, calibration)?;
    let mut peaks: Vec<_> = raw.iter().map(|&v| max(v) * gain).collect();
    let baseline = ((quantile(&mut peaks, 0.995) / 0.93 * 65.).ceil() / 65.).max(2.);
    let scene: Vec<_> = raw.iter().map(|p| p.map(|v| v * gain / baseline)).collect();
    if !gain.is_finite() || !baseline.is_finite() || !finite(&scene, PIXELS) {
        return Err("non-finite RAW exposure".into());
    }
    let lo = scene
        .as_flattened()
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    let hi = scene
        .as_flattened()
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    let range = [
        lo.max(-0.05641088) / 4.,
        hi.min(apple_log_decode(1.) as f32) / 4.,
    ];
    if range[0] >= range[1] {
        return Err("invalid Apple Log range".into());
    }
    let thumbnail = scene
        .as_flattened()
        .iter()
        .map(|&v| {
            let code = (encode_guide(v.into()) * 1023.).round_ties_even();
            (code * 65535. / 1023.).round_ties_even() as u16
        })
        .collect();
    let reduce = |pixels: &[Rgb]| -> Vec<Rgb> {
        resize(pixels, WIDTH, HEIGHT, LEARN_WIDTH, LEARN_HEIGHT)
            .into_iter()
            .map(|p| p.map(|v| v.clamp(0., 1.)))
            .collect()
    };
    // Blend on the guide grid before downsampling. Clipping each reduced
    // endpoint first would alter the residual at bright edges.
    let residual = blend(base, &bounded);
    Ok(GuideFit {
        pair: LearnedPair {
            source: reduce(base),
            target: reduce(&bounded),
            residual_target: reduce(&residual),
        },
        baseline,
        range,
        thumbnail,
        linear_luma: scene.into_iter().map(luma).collect(),
    })
}

impl GuideFit {
    /// Fit at the actual native guide lookup scale, after Main10 compression.
    pub fn tone_curve(
        &self,
        codes: &[Rgb],
        base: &[Rgb],
    ) -> Result<(AppleStyleGlobalToneCurve, Vec<f32>, Vec<f32>)> {
        if !finite(codes, PIXELS)
            || !finite(base, PIXELS)
            || self.range[0] >= self.range[1]
            || !self.range.iter().all(|x| x.is_finite())
        {
            return Err("invalid decoded LinearThumbnail".into());
        }
        let linear: Vec<_> = codes
            .iter()
            .map(|p| {
                p.map(|c| (decode_guide(c as f64) as f32 / 4.).clamp(self.range[0], self.range[1]))
            })
            .collect();
        let inputs: Vec<_> = linear
            .iter()
            .map(|p| p.map(|v| v * self.baseline))
            .collect();
        let mut x = Vec::new();
        let mut y = Vec::new();
        for (i, p) in inputs.iter().enumerate() {
            if train(i) {
                x.extend_from_slice(p);
                y.extend_from_slice(&base[i]);
            }
        }
        let gtc = apple_style_monotonic_global_tone_curve(&x, &y).map_err(err)?;
        if gtc.populated_bins < 2 {
            return Err("degenerate decoded LinearThumbnail".into());
        }
        let pred = apple_style_apply_global_tone_curve(inputs.as_flattened(), &gtc.linear_samples)
            .map_err(err)?;
        Ok((
            gtc,
            linear.into_iter().map(luma).collect(),
            pred.as_chunks::<3>().0.iter().copied().map(luma).collect(),
        ))
    }
}

pub fn regularize_key(learned: &[u8]) -> Result<Vec<u8>> {
    let facts = validate_apple_style_data(learned).map_err(err)?;
    if facts.minimum == facts.maximum {
        return Err("native Learn returned a constant coefficient buffer".into());
    }
    let mut key = apple_style_identity_data();
    for (a, b) in key
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(learned.as_chunks::<2>().0)
    {
        let value = f16::from_le_bytes(*a).to_f32();
        *a = f16::from_f32(value + SHARE * (f16::from_le_bytes(*b).to_f32() - value)).to_le_bytes();
    }
    if validate_apple_style_data(&key)
        .map_err(err)?
        .complete_identity
    {
        return Err("native Learn returned no image-dependent correction".into());
    }
    Ok(key)
}

fn blend(source: &[Rgb], target: &[Rgb]) -> Vec<Rgb> {
    source
        .iter()
        .zip(target)
        .map(|(a, b)| std::array::from_fn(|k| a[k] + SHARE * (b[k] - a[k])))
        .collect()
}

pub fn residual_codes(delta: &[Rgb], recovered: &[Rgb], expected: &[Rgb]) -> Result<()> {
    let n = LEARN_WIDTH * LEARN_HEIGHT;
    if [delta, recovered, expected].iter().any(|v| !finite(v, n))
        || delta.as_flattened().iter().any(|&v| v <= 0. || v >= 1.)
        || delta.iter().all(|p| *p == delta[0])
    {
        return Err("missing, constant or clipped native Style Delta".into());
    }
    let mse = recovered
        .as_flattened()
        .iter()
        .zip(expected.as_flattened())
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        / (3 * n) as f32;
    if mse.sqrt() > 0.002 {
        return Err(format!(
            "native Key 1 / Delta replay error {:.6}",
            mse.sqrt()
        ));
    }
    Ok(())
}

// Separable, antialiased Lanczos-3 on the small producer grids.
pub(super) fn resize(input: &[Rgb], w: usize, h: usize, ow: usize, oh: usize) -> Vec<Rgb> {
    let pass = |src: &[Rgb], width: usize, height: usize, out: usize| {
        let scale = width as f32 / out as f32;
        let radius = scale.max(1.);
        let sinc = |x: f32| {
            let a = std::f32::consts::PI * x;
            if a == 0. {
                1.
            } else {
                a.sin() / a
            }
        };
        let mut result = vec![[0.; 3]; height * out];
        for i in 0..out {
            let center = (i as f32 + 0.5) * scale - 0.5;
            let start = (center - 3. * radius).ceil().max(0.) as usize;
            let end = ((center + 3. * radius).floor() as usize + 1).min(width);
            let weights: Vec<_> = (start..end)
                .map(|k| {
                    let x = (k as f32 - center) / radius;
                    sinc(x) * sinc(x / 3.)
                })
                .collect();
            let sum = weights.iter().sum::<f32>();
            for y in 0..height {
                let row = &src[y * width + start..y * width + end];
                result[i * height + y] = std::array::from_fn(|c| {
                    row.iter()
                        .zip(&weights)
                        .map(|(pixel, v)| pixel[c] * v)
                        .sum::<f32>()
                        / sum
                });
            }
        }
        result
    };
    pass(&pass(input, w, h, ow), h, ow, oh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conservative_share_matches_for_native_coefficients_and_replay_target() {
        let identity = apple_style_identity_data();
        assert!(regularize_key(&identity).is_err());
        assert!(regularize_key(&vec![0; identity.len()]).is_err());
        let mut learned = identity.clone();
        learned[..2].copy_from_slice(&f16::from_f32(0.5).to_le_bytes());
        let key = regularize_key(&learned).unwrap();
        assert_eq!(&key[..2], &f16::from_f32(0.075).to_le_bytes());
        assert_eq!(&key[2..], &identity[2..]);
        assert_eq!(blend(&[[0.25; 3]], &[[0.75; 3]]), [[0.325; 3]]);
        learned[..2].copy_from_slice(&f16::NAN.to_le_bytes());
        assert!(regularize_key(&learned).is_err());
    }

    #[test]
    fn residual_requires_a_spatial_signal_and_accurate_native_replay() {
        let mut delta = vec![[0.5; 3]; LEARN_WIDTH * LEARN_HEIGHT];
        let expected = vec![[0.2; 3]; delta.len()];
        assert!(residual_codes(&delta, &expected, &expected).is_err());
        delta[1][2] = 0.501;
        residual_codes(&delta, &expected, &expected).unwrap();
        assert!(residual_codes(&delta, &delta, &expected).is_err());
        delta[1][2] = 1.0;
        assert!(residual_codes(&delta, &expected, &expected).is_err());
    }

    #[test]
    fn dng_thumbnail_retains_the_camera_log_toe_and_fits_after_gain() {
        let encoded = |x: f32| {
            if x < 0.01 {
                47.287_113 * (x + 0.05641088).powi(2)
            } else {
                0.08550479 * (x + 0.00964052).log2() + 0.69336945
            }
        };
        let fit = GuideFit {
            pair: LearnedPair {
                source: vec![],
                target: vec![],
                residual_target: vec![],
            },
            baseline: 8.,
            range: [-0.014, 0.5],
            thumbnail: vec![],
            linear_luma: vec![],
        };
        let codes = (0..PIXELS)
            .map(|i| [encoded([0., 0.125, 0.25][i % 3]); 3])
            .collect::<Vec<_>>();
        let base = (0..PIXELS)
            .map(|i| [[0., 0.25, 0.5][i % 3]; 3])
            .collect::<Vec<_>>();
        let (curve, linear, mapped) = fit.tone_curve(&codes, &base).unwrap();
        assert!(linear[0].abs() < 1e-6, "black decoded as {}", linear[0]);
        assert!((linear[1] - 0.03125).abs() < 1e-6);
        assert_eq!(curve.populated_bins, 3);
        assert!((mapped[1] - 0.25).abs() < 0.002);
        assert!((curve.linear_samples[128] - 0.5).abs() < 0.002);
    }
}
