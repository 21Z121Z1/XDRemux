//! Live Photo tone reconstruction on the coded video canvas.
mod motion;

use super::curves::{eval_grid_ev, quantile};
use super::{
    apple_log_inverse, eval_luma_grid_y, fit_monotone_local_grid_weighted, invalid,
    positive_luminance, render_deltm_color, sample_bilinear, smoothstep, Bt2100Shoulder,
    MonotoneCurveBoard, Result, DELTM_BOARD_COLUMNS, DELTM_BOARD_ROWS, EPS, HDR_MASTER_HEADROOM,
};
use crate::LinearPixel;

pub use motion::{register_video_luma, GlobalMotion, MotionFit};

pub const LIVE_CLIP_THRESHOLD: f32 = 0.90;
pub const NATIVE_DIFFUSE_KNEE: f32 = 0.70;
const HIGHLIGHT_KNEE: f32 = 0.80;
const KEYFRAME_SIGMA: f64 = 1.25;
const KEYFRAME_REACH: usize = 2;

pub fn decode_live_thumbnail(codes: &[LinearPixel], key4: f64, h: f64) -> Result<Vec<[f32; 1]>> {
    let scale = key4 * h;
    if !scale.is_finite() || key4 <= 0. || h <= 0. {
        return Err(invalid("invalid video LinearThumbnail key 4 or h"));
    }
    // H.273 linear BT.2020 to XYZ has this Y row. Converting the
    // thumbnail's linear RGB to Display P3 first would yield the same Y
    // before gamut clipping. Signed values in the Apple Log toe are retained
    // through the luminance projection.
    codes
        .iter()
        .map(|p| {
            let rgb = [p[0], p[1], p[2]].map(|v| apple_log_inverse(f64::from(v)));
            let y = ((rgb[0] * 0.2627 + rgb[1] * 0.6780 + rgb[2] * 0.0593) * scale) as f32;
            if p.iter().all(|v| v.is_finite()) && y.is_finite() {
                Ok([y.max(EPS as f32)])
            } else {
                Err(invalid("invalid video Apple Log thumbnail pixels"))
            }
        })
        .collect()
}

pub struct LiveKeyframe {
    pub frame_index: usize,
    pub pts_seconds: f64,
    board: MonotoneCurveBoard,
    scene_y: Vec<[f32; 1]>,
}

impl LiveKeyframe {
    pub fn fit(
        frame_index: usize,
        pts_seconds: f64,
        frame_y: &[[f32; 1]],
        scene_y: Vec<[f32; 1]>,
        (width, height): (usize, usize),
    ) -> Result<Self> {
        let dimensions = (width, height);
        if !pts_seconds.is_finite()
            || width.checked_mul(height) != Some(frame_y.len())
            || frame_y.len() != scene_y.len()
            || width <= 10
            || height <= 10
        {
            return Err(invalid("invalid video curve fit geometry"));
        }
        let log = |&[y]: &[f32; 1]| y.max(EPS as f32).log2();
        let weights = frame_y
            .iter()
            .zip(&scene_y)
            .enumerate()
            .map(|(i, (a, b))| {
                f32::from(
                    (5..width - 5).contains(&(i % width))
                        && (5..height - 5).contains(&(i / width))
                        && a[0] > 8e-5
                        && b[0] > 8e-5,
                )
            })
            .collect::<Vec<_>>();
        let board = fit_monotone_local_grid_weighted(
            &frame_y.iter().map(log).collect::<Vec<_>>(),
            &scene_y.iter().map(log).collect::<Vec<_>>(),
            &weights,
            dimensions,
        )?;
        Ok(Self {
            frame_index,
            pts_seconds,
            board,
            scene_y,
        })
    }
}

pub struct LiveCurveSequence {
    keys: Vec<LiveKeyframe>,
    /// Frame coordinates to the first frame's coordinates.
    origin: Vec<GlobalMotion>,
    thumb_size: (usize, usize),
}

impl LiveCurveSequence {
    pub fn new(
        mut keys: Vec<LiveKeyframe>,
        origin: Vec<GlobalMotion>,
        thumb_size: (usize, usize),
    ) -> Result<Self> {
        if keys.len() < 2
            || keys
                .windows(2)
                .any(|p| p[0].pts_seconds >= p[1].pts_seconds)
            || keys.iter().any(|k| {
                k.frame_index >= origin.len()
                    || thumb_size.0.checked_mul(thumb_size.1) != Some(k.scene_y.len())
            })
        {
            return Err(invalid("invalid Live Photo curve timeline"));
        }
        let mut knots = keys
            .iter()
            .flat_map(|k| k.board.knots_ev().iter().copied())
            .collect::<Vec<_>>();
        knots.sort_unstable_by(f64::total_cmp);
        knots.dedup();
        let mut smoothed = Vec::with_capacity(keys.len());
        for (index, center) in keys.iter().enumerate() {
            let first = index.saturating_sub(KEYFRAME_REACH);
            let last = (index + KEYFRAME_REACH + 1).min(keys.len());
            let contributors = keys[first..last]
                .iter()
                .map(|other| {
                    let distance = (other.pts_seconds - center.pts_seconds) / KEYFRAME_SIGMA;
                    (
                        (-0.5 * distance * distance).exp(),
                        other,
                        origin[center.frame_index].then(origin[other.frame_index].inverse()),
                    )
                })
                .collect::<Vec<_>>();
            let total: f64 = contributors.iter().map(|v| v.0).sum();
            let mut nodes = vec![0.; DELTM_BOARD_ROWS * DELTM_BOARD_COLUMNS * knots.len()];
            for (node, values) in nodes.chunks_exact_mut(knots.len()).enumerate() {
                let x = (f64::from((node % DELTM_BOARD_COLUMNS) as u32) + 0.5)
                    / DELTM_BOARD_COLUMNS as f64;
                let y = (f64::from((node / DELTM_BOARD_COLUMNS) as u32) + 0.5)
                    / DELTM_BOARD_ROWS as f64;
                for &(weight, other, motion) in &contributors {
                    let (x, y) = motion.apply(x, y);
                    for (v, &knot) in values.iter_mut().zip(&knots) {
                        *v += weight / total * eval_grid_ev(&other.board, knot, x, y);
                    }
                }
            }
            smoothed.push(MonotoneCurveBoard::from_nodes(knots.clone(), nodes)?);
        }
        for (key, board) in keys.iter_mut().zip(smoothed) {
            key.board = board;
        }
        Ok(Self {
            keys,
            origin,
            thumb_size,
        })
    }

    pub fn frame(&self, index: usize, pts_seconds: f64) -> Result<LiveFrameCurves<'_>> {
        let origin = *self
            .origin
            .get(index)
            .ok_or_else(|| invalid("frame outside motion timeline"))?;
        if !pts_seconds.is_finite() {
            return Err(invalid("invalid video frame time"));
        }
        let right = self
            .keys
            .partition_point(|key| key.pts_seconds < pts_seconds)
            .min(self.keys.len() - 1);
        let left = if pts_seconds >= self.keys[right].pts_seconds {
            right
        } else {
            right.saturating_sub(1)
        };
        let a = &self.keys[left];
        let b = &self.keys[right];
        let amount = if left == right {
            0.
        } else {
            (pts_seconds - a.pts_seconds) / (b.pts_seconds - a.pts_seconds)
        };
        Ok(LiveFrameCurves {
            first: a,
            last: b,
            amount,
            thumb: self.thumb_size,
            first_motion: origin.then(self.origin[a.frame_index].inverse()),
            last_motion: origin.then(self.origin[b.frame_index].inverse()),
        })
    }
}

pub struct LiveFrameCurves<'a> {
    first: &'a LiveKeyframe,
    last: &'a LiveKeyframe,
    amount: f64,
    first_motion: GlobalMotion,
    last_motion: GlobalMotion,
    thumb: (usize, usize),
}

impl LiveFrameCurves<'_> {
    fn scene(&self, input_y: f32, x: f64, y: f64) -> f32 {
        let (ax, ay) = self.first_motion.apply(x, y);
        let a = eval_luma_grid_y(&self.first.board, input_y, ax, ay);
        if self.amount == 0. {
            return a;
        }
        let (bx, by) = self.last_motion.apply(x, y);
        let b = eval_luma_grid_y(&self.last.board, input_y, bx, by);
        geometric_blend(a, b, self.amount)
    }

    fn core(&self, current_y: f32, peak: f32, x: f64, y: f64) -> f32 {
        if peak <= LIVE_CLIP_THRESHOLD {
            return current_y;
        }
        let sample = |key: &LiveKeyframe, motion: GlobalMotion| {
            let (sx, sy) = motion.apply(x, y);
            sample_bilinear(
                &key.scene_y,
                self.thumb,
                sx * self.thumb.0 as f64 - 0.5,
                sy * self.thumb.1 as f64 - 0.5,
            )[0]
        };
        let a = sample(self.first, self.first_motion);
        let observation = if self.amount == 0. {
            a
        } else {
            geometric_blend(a, sample(self.last, self.last_motion), self.amount)
        };
        // Test the same coded pixel at admission and when applying the
        // observation. Only positive scene energy within the clipped core enters.
        super::recover_clipped_highlight_core(current_y, observation, peak, LIVE_CLIP_THRESHOLD)
    }

    pub fn de_ltm_y(&self, unstyled_y: f32, sdr_peak: f32, x: f64, y: f64) -> f32 {
        const GAMMA_ONE: Bt2100Shoulder = Bt2100Shoulder { gamma_ootf: 1. };
        GAMMA_ONE.map_luminance(self.core(self.scene(unstyled_y, x, y), sdr_peak, x, y))
    }

    pub fn native_y(
        &self,
        sdr_y: f32,
        sdr_peak: f32,
        x: f64,
        y: f64,
        anchor: NativeLookAnchor,
    ) -> f32 {
        let weight = smoothstep(sdr_y, NATIVE_DIFFUSE_KNEE, HIGHLIGHT_KNEE);
        if weight == 0. {
            return sdr_y;
        }
        let display_y = self.de_ltm_y(sdr_y, sdr_peak, x, y);
        geometric_blend(sdr_y, anchor.map(display_y).max(sdr_y), f64::from(weight))
    }

    pub fn render(
        &self,
        color: &LinearPixel,
        sdr: &LinearPixel,
        x: f64,
        y: f64,
        anchor: Option<NativeLookAnchor>,
    ) -> LinearPixel {
        let y_in = positive_luminance(color);
        let peak = sdr[0].max(sdr[1]).max(sdr[2]);
        let y_out = match anchor {
            Some(calibration) => self.native_y(y_in, peak, x, y, calibration),
            None => self.de_ltm_y(y_in, peak, x, y),
        };
        render_deltm_color(
            [color[0], color[1], color[2]],
            y_out,
            peak,
            LIVE_CLIP_THRESHOLD,
            None,
        )
    }
}

fn geometric_blend(a: f32, b: f32, amount: f64) -> f32 {
    let a = f64::from(a).max(EPS).log2();
    let b = f64::from(b).max(EPS).log2();
    (a + (b - a) * amount).exp2() as f32
}

#[derive(Clone, Copy)]
pub struct NativeLookAnchor {
    slope: f64,
    offset_ev: f64,
    headroom: f32,
}

impl NativeLookAnchor {
    /// Fit the p90 and p99 of co-located video and still highlights in log
    /// luminance. The same measured transform applies to every video frame.
    pub fn fit(video: impl Iterator<Item = (f32, f32)>, headroom: f32) -> Result<Self> {
        if !headroom.is_finite() || headroom <= 1. {
            return Err(invalid(
                "native-look video requires a resolved HDR still headroom",
            ));
        }
        let headroom = headroom.min((HDR_MASTER_HEADROOM as f32).next_down());
        let (mut video, mut still): (Vec<f64>, Vec<f64>) = video
            .filter(|(v, s)| v.is_finite() && s.is_finite() && *v > 0. && *s > 0.)
            .map(|(v, s)| (f64::from(v).log2(), f64::from(s.min(headroom)).log2()))
            .unzip();
        if video.len() < 16 {
            return Ok(Self {
                slope: 1.,
                offset_ev: 0.,
                headroom,
            });
        }
        video.sort_unstable_by(f64::total_cmp);
        still.sort_unstable_by(f64::total_cmp);
        let v90 = quantile(&video, 0.90);
        let s90 = quantile(&still, 0.90);
        let spread = quantile(&video, 0.99) - v90;
        let slope = if spread > 0.05 {
            ((quantile(&still, 0.99) - s90) / spread).clamp(0.5, 1.6)
        } else {
            1.
        };
        let offset_ev = s90 - slope * v90;
        Ok(Self {
            slope,
            offset_ev,
            headroom,
        })
    }

    pub fn map(self, y: f32) -> f32 {
        let y = f64::from(y).max(EPS);
        (y.log2() * self.slope + self.offset_ev)
            .exp2()
            .min(f64::from(self.headroom)) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simple_key(frame_index: usize, pts_seconds: f64, offset: f64) -> LiveKeyframe {
        let nodes = [offset, offset + 1.].repeat(DELTM_BOARD_ROWS * DELTM_BOARD_COLUMNS);
        LiveKeyframe {
            frame_index,
            pts_seconds,
            board: MonotoneCurveBoard::from_nodes(vec![0., 1.], nodes).unwrap(),
            scene_y: vec![[12.]; 8 * 8],
        }
    }

    #[test]
    fn moving_frame_uses_the_same_scene_nodes_during_smoothing_and_evaluation() {
        let key = |index, time, shift| {
            let mut nodes = Vec::new();
            for _ in 0..DELTM_BOARD_ROWS {
                for x in 0..DELTM_BOARD_COLUMNS {
                    let offset = (x as f64 + 0.5) / DELTM_BOARD_COLUMNS as f64 + shift;
                    nodes.extend([offset, offset + 1.]);
                }
            }
            LiveKeyframe {
                frame_index: index,
                pts_seconds: time,
                board: MonotoneCurveBoard::from_nodes(vec![0., 1.], nodes).unwrap(),
                scene_y: vec![[1.]; 8 * 8],
            }
        };
        let motion = |dx| GlobalMotion::similarity([1., 0., dx, 0.], 4. / 3.);
        let sequence = LiveCurveSequence::new(
            vec![key(0, 0., 0.), key(2, 0.5, 0.1)],
            vec![motion(0.), motion(0.18), motion(0.1)],
            (8, 8),
        )
        .unwrap();
        let measured = sequence.frame(1, 0.25).unwrap().scene(1., 0.4, 0.5).log2();
        assert!((measured - 0.58).abs() < 1e-5, "{measured}");
    }

    #[test]
    fn two_sided_smoothing_and_pts_interpolation_keep_diffuse_native() {
        let curves = LiveCurveSequence::new(
            vec![simple_key(0, 0., 0.), simple_key(2, 0.5, 2.)],
            vec![GlobalMotion::IDENTITY; 3],
            (8, 8),
        )
        .unwrap();
        let start = curves.frame(0, 0.).unwrap().scene(1., 0.3, 0.3);
        let middle = curves.frame(1, 0.25).unwrap();
        let end = curves.frame(2, 0.5).unwrap().scene(1., 0.3, 0.3);
        assert!(start > 1. && end < 4.);
        assert!((middle.scene(1., 0.3, 0.3) - 2.).abs() < 1e-5);
        let anchor = NativeLookAnchor::fit(
            (0..20).map(|i| (1. + i as f32 / 20., 2.5 + i as f32 / 10.)),
            4.,
        )
        .unwrap();
        for y in [0., 0.1, 0.55, NATIVE_DIFFUSE_KNEE] {
            assert_eq!(middle.native_y(y, 1., 0.4, 0.4, anchor), y);
        }
        assert_eq!(middle.core(2., LIVE_CLIP_THRESHOLD, 0.4, 0.4), 2.);
        assert!(middle.core(2., 0.97, 0.4, 0.4) > 2.);
        assert!(middle.native_y(0.9, 1., 0.4, 0.4, anchor) > 0.9);
    }
}
