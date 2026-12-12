use super::{err, finite, Directory, Result, Rgb, PIXELS};
use crate::apple_photographic_styles::solve_linear_system;

type Matrix = [Rgb; 3];
const BRADFORD: Matrix = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];
const PROPHOTO: Matrix = [
    [0.7976749, 0.1351917, 0.0313534],
    [0.2880402, 0.7118741, 0.0000857],
    [0., 0., 0.825_21],
];
const P3: Matrix = [
    [0.48657095, 0.26566768, 0.19821729],
    super::Y,
    [0., 0.04511338, 1.0439444],
];
const D50: Rgb = [0.3457 / 0.3585, 1., 0.2958 / 0.3585];
const D65: Rgb = [0.3127 / 0.3290, 1., 0.3583 / 0.3290];

fn apply(m: Matrix, v: Rgb) -> Rgb {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}
fn product(a: Matrix, b: Matrix) -> Matrix {
    a.map(|r| std::array::from_fn(|j| r[0] * b[0][j] + r[1] * b[1][j] + r[2] * b[2][j]))
}
fn inverse(a: Matrix) -> Result<Matrix> {
    let mut m = [[0.; 3]; 3];
    let a: Vec<_> = a.as_flattened().iter().map(|x| *x as f64).collect();
    for j in 0..3 {
        let mut v = [0.; 3];
        v[j] = 1.;
        let col = solve_linear_system(&a, &v).map_err(err)?;
        for i in 0..3 {
            m[i][j] = col[i] as f32;
        }
    }
    Ok(m)
}
fn adapt(from: Rgb, to: Rgb) -> Result<Matrix> {
    let a = apply(BRADFORD, from);
    let b = apply(BRADFORD, to);
    if a.iter().any(|x| *x <= 0.) {
        return Err("invalid DNG white point".into());
    }
    Ok(product(
        inverse(BRADFORD)?,
        std::array::from_fn(|i| BRADFORD[i].map(|x| x * b[i] / a[i])),
    ))
}

pub struct CameraProfile {
    d65: [f64; 9],
    tungsten: [f64; 9],
    neutral: Rgb,
    exposure: f32,
    hue: Option<(Vec<f32>, Vec<f32>)>,
    curve: ToneCurve,
}

impl CameraProfile {
    pub(super) fn read(d: &Directory<'_>) -> Result<Self> {
        if (
            d.integer(50778).map_err(err)?,
            d.integer(50779).map_err(err)?,
        ) != (21, 17)
            || d.numbers::<3>(50727).map_err(err)? != [1.; 3]
            || [50723, 50724, 50964, 50965, 50981, 50982, 51109]
                .iter()
                .any(|tag| d.has(*tag))
            || (d.has(51107) && d.integer(51107).map_err(err)? != 0)
        {
            return Err("unsupported DNG illuminants or profile transforms".into());
        }
        let hue = if d.has(50937) || d.has(50938) || d.has(50939) {
            if d.numbers::<3>(50937).map_err(err)? != [36., 20., 20.] {
                return Err("unsupported HueSatMap dimensions".into());
            }
            let a = d.floats(50938, 43200).map_err(err)?;
            let b = d.floats(50939, 43200).map_err(err)?;
            if a.iter().chain(&b).any(|x| x.abs() > 360.) {
                return Err("invalid HueSatMap".into());
            }
            Some((a, b))
        } else {
            None
        };
        let [ev] = d.numbers::<1>(50730).map_err(err)?;
        let neutral = d.numbers::<3>(50728).map_err(err)?.map(|x| x as f32);
        if !(-16.0..=16.0).contains(&ev) || neutral.iter().any(|v| *v <= 0.) {
            return Err("invalid DNG exposure or AsShotNeutral".into());
        }
        let peak = neutral.into_iter().fold(0., f32::max);
        Ok(Self {
            d65: d.numbers(50721).map_err(err)?,
            tungsten: d.numbers(50722).map_err(err)?,
            neutral: neutral.map(|v| v / peak),
            exposure: ev.exp2() as f32,
            hue,
            curve: ToneCurve::new(&d.floats(50940, 256).map_err(err)?)?,
        })
    }

    fn camera_to_xyz(&self, kelvin: f64) -> Result<(Matrix, f64)> {
        let w = ((1. / kelvin - 1. / 2850.) / (1. / 6500. - 1. / 2850.)).clamp(0., 1.);
        let matrix = std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let k = 3 * i + j;
                (w * self.d65[k] + (1. - w) * self.tungsten[k]) as f32
            })
        });
        Ok((inverse(matrix)?, w))
    }

    // Solve the white point in the interpolated camera space. The measured
    // profile only supports D65 and illuminant A, with unit analog balance.
    // McCamy (1992), DOI 10.1002/col.5080170211, estimates CCT near the locus.
    fn as_shot_temperature(&self) -> Result<f64> {
        let mut k = 5000.0;
        for _ in 0..24 {
            let [x, y, z] = apply(self.camera_to_xyz(k)?.0, self.neutral).map(f64::from);
            if ![x, y, z].iter().all(|c| c.is_finite() && *c > 0.0) {
                return Err("invalid as-shot camera white".into());
            }
            let sum = x + y + z;
            let n = (x / sum - 0.3320) / (y / sum - 0.1858);
            let next = ((-449.0 * n + 3525.0) * n - 6823.3) * n + 5520.33;
            if !(2850.0..=6600.0).contains(&next) {
                return Err("unsupported as-shot color temperature".into());
            }
            if (next - k).abs() < 0.1 {
                return Ok(next);
            }
            k = (k + next) * 0.5;
        }
        Err("as-shot color temperature did not converge".into())
    }

    /// Experimental profile-only guides for a linear unrotated camera raster.
    /// There is no second RAW decoder on this path. Check alignment against
    /// the embedded JPEG and keep this observation separate from RAW 9 replay.
    pub fn fit_camera_guides(
        &self,
        camera: &[Rgb],
        base: &[Rgb],
        hdr: &[Rgb],
    ) -> Result<super::GuideFit> {
        let kelvin = self.as_shot_temperature()?;
        let (reference, target) = self.render(camera, kelvin)?;
        super::fit::fit_profile(&reference, &target, base, hdr)
    }

    pub fn render(&self, camera: &[Rgb], kelvin: f64) -> Result<(Vec<Rgb>, Vec<Rgb>)> {
        if !finite(camera, PIXELS) || !(1000.0..=50000.0).contains(&kelvin) {
            return Err("invalid camera raster or illuminant".into());
        }
        let (xyz, w) = self.camera_to_xyz(kelvin)?;
        let wb = apply(xyz, self.neutral);
        if wb.iter().any(|v| !v.is_finite() || *v <= 0.) {
            return Err("invalid camera white".into());
        }
        let to_d50 = adapt(wb.map(|v| v / wb[1]), D50)?;
        let xyz50 = product(to_d50, xyz);
        let scale = apply(xyz50, self.neutral)[1];
        let to_pro = product(inverse(PROPHOTO)?, xyz50).map(|row| row.map(|v| v / scale));
        let to_p3 = product(inverse(P3)?, product(adapt(D50, D65)?, PROPHOTO));
        let linear = product(to_p3, to_pro);
        let table = self.hue.as_ref().map(|(a, b)| {
            a.iter()
                .zip(b)
                .map(|(x, y)| y + (*x - y) * w as f32)
                .collect::<Vec<_>>()
        });
        let mut scene = Vec::with_capacity(PIXELS);
        let mut target = Vec::with_capacity(PIXELS);
        for &pixel in camera {
            scene.push(apply(linear, pixel));
            let clipped = std::array::from_fn(|i| pixel[i].min(self.neutral[i]));
            let mut rgb = apply(to_pro, clipped).map(|v| v.clamp(0., 1.));
            if let Some(lut) = &table {
                rgb = hue_sat(rgb, lut);
            }
            rgb = rgb.map(|v| (v * self.exposure).clamp(0., 1.));
            let lo = rgb.into_iter().fold(1., f32::min);
            let hi = rgb.into_iter().fold(0., f32::max);
            let lower = self.curve.sample(lo);
            let slope = if hi > lo {
                (self.curve.sample(hi) - lower) / (hi - lo)
            } else {
                1.
            };
            target.push(apply(to_p3, rgb.map(|v| lower + (v - lo) * slope)));
        }
        if !finite(&scene, PIXELS) || !finite(&target, PIXELS) {
            return Err("invalid rendered DNG profile".into());
        }
        Ok((scene, target))
    }
}

// The embedded tables have 36 cyclic hue samples, 20 saturations and 20 values.
fn hue_sat([r, g, b]: Rgb, lut: &[f32]) -> Rgb {
    let v = r.max(g).max(b);
    let span = v - r.min(g).min(b);
    let h = if span == 0. {
        0.
    } else if v == r {
        (g - b) / span
    } else if v == g {
        2. + (b - r) / span
    } else {
        4. + (r - g) / span
    };
    let h = h.rem_euclid(6.);
    let s = span / v.max(1e-15);
    let mut delta = [0.; 3];
    let weights = |x: f32| [(x as usize, 1. - x.fract()), (x as usize + 1, x.fract())];
    for (vi, vw) in weights(v * 19.) {
        for (hi, hw) in weights(h * 6.) {
            for (si, sw) in weights(s * 19.) {
                let offset = ((vi.min(19) * 36 + hi % 36) * 20 + si.min(19)) * 3;
                for c in 0..3 {
                    delta[c] += lut[offset + c] * (vw * hw * sw);
                }
            }
        }
    }
    let h = (h + delta[0] / 60.).rem_euclid(6.);
    let s = (s * delta[1]).clamp(0., 1.);
    let v = (v * delta[2]).clamp(0., 1.);
    let p = v * (1. - s);
    let q = v * (1. - s * h.fract());
    let t = v * (1. - s * (1. - h.fract()));
    [
        [v, t, p],
        [q, v, p],
        [p, v, t],
        [p, q, v],
        [t, p, v],
        [v, p, q],
    ][h as usize % 6]
}

// Natural cubic spline through the embedded (input, output) knots.
struct ToneCurve {
    points: Vec<[f32; 2]>,
    second: Vec<f32>,
}
impl ToneCurve {
    fn new(values: &[f32]) -> Result<Self> {
        let points = values.as_chunks::<2>().0.to_vec();
        let n = points.len();
        if n < 2
            || points[0][0] != 0.
            || points[n - 1][0] != 1.
            || points.windows(2).any(|p| p[1][0] - p[0][0] < 1e-7)
            || values.iter().any(|v| !(0.0..=1.0).contains(v))
        {
            return Err("invalid ProfileToneCurve".into());
        }
        let mut second = vec![0.; n];
        let mut upper = vec![0.; n];
        for i in 1..n - 1 {
            let [[a, x], [b, y], [c, z]] = [points[i - 1], points[i], points[i + 1]];
            let diag = 2. * (c - a) - (b - a) * upper[i - 1];
            upper[i] = (c - b) / diag;
            second[i] =
                (6. * ((z - y) / (c - b) - (y - x) / (b - a)) - (b - a) * second[i - 1]) / diag;
        }
        for i in (1..n - 1).rev() {
            second[i] -= upper[i] * second[i + 1];
        }
        Ok(Self { points, second })
    }
    fn sample(&self, v: f32) -> f32 {
        let j = self
            .points
            .partition_point(|p| p[0] < v)
            .clamp(1, self.points.len() - 1);
        let [x, y] = self.points[j - 1];
        let [u, z] = self.points[j];
        let h = u - x;
        let b = (v - x) / h;
        let a = 1. - b;
        a * y
            + b * z
            + ((a * a * a - a) * self.second[j - 1] + (b * b * b - b) * self.second[j]) * h * h / 6.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn as_shot_neutral_recovers_daylight_and_rejects_invalid_whites() {
        let identity = [1., 0., 0., 0., 1., 0., 0., 0., 1.];
        let mut profile = CameraProfile {
            d65: identity,
            tungsten: identity,
            neutral: [0.95047, 1., 1.08883],
            exposure: 1.,
            hue: None,
            curve: ToneCurve::new(&[0., 0., 0.5, 0.5, 1., 1.]).unwrap(),
        };
        assert!((profile.as_shot_temperature().unwrap() - 6504.).abs() < 5.);
        assert!(profile.fit_camera_guides(&[[0.; 3]], &[], &[]).is_err());
        profile.neutral = [1., 0., 0.];
        assert!(profile.as_shot_temperature().is_err());
        profile.neutral = [1., 1., 1.];
        profile.d65 = [0.; 9];
        profile.tungsten = [0.; 9];
        assert!(profile.as_shot_temperature().is_err());
    }

    #[test]
    fn neutral_lut_and_natural_spline() {
        let lut = [0., 1., 1.].repeat(36 * 20 * 20);
        for rgb in [[0.; 3], [1.; 3], [0.8, 0.1, 0.3], [0., 0.2, 0.8]] {
            for (a, b) in hue_sat(rgb, &lut).into_iter().zip(rgb) {
                assert!((a - b).abs() < 1e-6)
            }
        }
        let curve = ToneCurve::new(&[0., 0., 0.5, 0.25, 1., 1.]).unwrap();
        assert!((curve.sample(0.25) - 0.078125).abs() < 1e-6);
        assert!(ToneCurve::new(&[0., 0., 0., 0.4, 1., 1.]).is_err());
    }
}
