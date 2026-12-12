//! Cross-platform portable inference policy primitives, backend routing
//! preferences, SigLIP scene score calibration, MediaPipe 478->76 landmark
//! topology mapping, and SAM prompt construction.
//!
//! Model runners produce raw observations only; all admission, mapping, and
//! scene/portrait decisions remain owned by `xdremux-engine`.

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use crate::apple_photographic_styles::AppleStyleSceneScores;
use crate::apple_texture_stats::{TextureNormalizedPoint, TextureNormalizedRect};

/// User/host inference backend preference for Apple Portrait and Styles features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InferenceBackendPreference {
    /// macOS 27 arm64 defaults to the native Apple Adapter; all other hosts
    /// automatically use the cross-platform portable ONNX backend.
    #[default]
    Auto,
    /// Explicitly use the cross-platform portable ONNX + Rust media backend.
    Portable,
    /// Explicitly require the native macOS Apple Adapter.
    Apple,
}

impl InferenceBackendPreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Portable => "portable",
            Self::Apple => "apple",
        }
    }
}

impl FromStr for InferenceBackendPreference {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "portable" => Ok(Self::Portable),
            "apple" => Ok(Self::Apple),
            _ => Err("inference backend must be auto, portable, or apple"),
        }
    }
}

/// Pluggable ONNX model quality profile selected from `models.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PortableModelProfile {
    /// Lightweight default stack (Apache-2.0 / MIT / BSD weights only).
    #[default]
    Standard,
    /// Higher-accuracy optional stack (Apache-2.0 / MIT / GPL-3.0 weights only).
    HighQuality,
}

impl PortableModelProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::HighQuality => "high-quality",
        }
    }
}

impl FromStr for PortableModelProfile {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "standard" => Ok(Self::Standard),
            "high-quality" | "hq" => Ok(Self::HighQuality),
            _ => Err("model profile must be standard or high-quality"),
        }
    }
}

/// Explicit validation evidence class so portable structural verification is
/// never confused with macOS native framework or Apple Photos device verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationEvidenceClass {
    /// Verified by pure-Rust container, payload, plist, and MakerNote readback.
    PortableStructural,
    /// Verified by macOS Apple framework readback (ImageIO / AVFoundation / NUAssetLoader).
    NativeFramework,
}

impl VerificationEvidenceClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortableStructural => "portable-structural",
            Self::NativeFramework => "native-framework",
        }
    }
}

/// Raw cosine-similarity logits produced by SigLIP for the four scene prompt
/// families plus a neutral scene anchor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SiglipSceneLogits {
    pub food: f64,
    pub sunset: f64,
    pub indoor: f64,
    pub outdoor: f64,
    /// Optional neutral prompt logit (e.g. "a general everyday photograph")
    /// used to suppress false positives when no specialized scene dominates.
    pub neutral: Option<f64>,
}

/// Errors emitted while validating or mapping portable model observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortableInferenceError {
    NonFiniteInput(&'static str),
    InvalidLandmarkCount { actual: usize, minimum: usize },
    InvalidFaceRoi,
}

impl fmt::Display for PortableInferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteInput(name) => {
                write!(f, "portable inference input {name} is not finite")
            }
            Self::InvalidLandmarkCount { actual, minimum } => write!(
                f,
                "MediaPipe face landmarks have {actual} points; expected at least {minimum}"
            ),
            Self::InvalidFaceRoi => f.write_str("portable face ROI is invalid"),
        }
    }
}

impl Error for PortableInferenceError {}

/// Calibrate raw SigLIP scene logits into `[0, 1]` probabilities compatible
/// with `resolve_apple_style_scene_type`.
///
/// Raw SigLIP sigmoid activations sit near `0.0001..0.05` and cannot directly
/// trigger the Vision-calibrated scene thresholds (`0.08` food/sunset, `0.15`
/// indoor/outdoor). Conversely, a naive softmax outputs `0.20` on neutral ties
/// and would falsely trigger `food >= 0.08`. A margin-gated logistic response
/// relative to the neutral scene baseline keeps ambiguous scenes safely below
/// `0.08` while passing clear scene winners cleanly into `resolve_apple_style_scene_type`.
pub fn calibrate_siglip_scene_scores(
    logits: SiglipSceneLogits,
) -> Result<AppleStyleSceneScores, PortableInferenceError> {
    for (name, value) in [
        ("food", logits.food),
        ("sunset", logits.sunset),
        ("indoor", logits.indoor),
        ("outdoor", logits.outdoor),
    ] {
        if !value.is_finite() {
            return Err(PortableInferenceError::NonFiniteInput(name));
        }
    }
    if let Some(neutral) = logits.neutral {
        if !neutral.is_finite() {
            return Err(PortableInferenceError::NonFiniteInput("neutral"));
        }
    }

    let raw_four = [logits.food, logits.sunset, logits.indoor, logits.outdoor];
    let mean_four = raw_four.iter().sum::<f64>() / 4.0;
    let baseline = logits.neutral.unwrap_or(mean_four);
    let max_val = raw_four
        .into_iter()
        .chain([baseline])
        .fold(f64::NEG_INFINITY, f64::max);
    let min_val = raw_four
        .into_iter()
        .chain([baseline])
        .fold(f64::INFINITY, f64::min);
    let span = max_val - min_val;

    // Unscaled cosine similarities occupy ~[0, 0.35] (span <= 0.5);
    // logit-scaled SigLIP outputs span several logit units.
    let (scale, margin) = if span <= 0.5 {
        (45.0, 0.07)
    } else {
        (2.0, 1.5)
    };
    let sigmoid = |v: f64| -> f64 {
        let z = scale * ((v - baseline) - margin);
        (1.0 / (1.0 + (-z).exp())).clamp(0.0, 1.0)
    };

    Ok(AppleStyleSceneScores {
        food: sigmoid(logits.food),
        sunset: sigmoid(logits.sunset),
        indoor: sigmoid(logits.indoor),
        outdoor: sigmoid(logits.outdoor),
    })
}

/// Deterministic MediaPipe FaceMesh (468 or 478 points, upright image
/// coordinates `[0, 1]`) -> 76-point `faceLandmarkType = 1` landmark mapper.
///
/// MediaPipe FaceMesh topology (Apache-2.0):
/// - Viewer-left eye (subject right eye): corners `33` (outer), `133` (inner),
///   lower lid `163`, `153`, upper lid `160`, `158`, iris center `468` (or eye midpoint).
/// - Viewer-right eye (subject left eye): corners `263` (outer), `362` (inner),
///   lower lid `390`, `380`, upper lid `387`, `385`, iris center `473` (or eye midpoint).
/// - Viewer-left brow: `[46, 52, 55, 107, 105, 70]`
/// - Viewer-right brow: `[276, 282, 285, 336, 334, 300]`
/// - Outer lips (14 pts clockwise from viewer-left corner):
///   `[61, 40, 37, 0, 267, 270, 409, 291, 375, 321, 405, 17, 181, 91]`
/// - Inner lips (6 pts): `[13, 14, 82, 312, 87, 317]`
/// - Nose (13 pts: bridge `168, 6, 197, 195`, tip/base/alae `5, 4, 1, 19, 94, 2, 98, 327, 48`)
/// - Face jawline contour (17 pts from viewer-right temple `356` down to chin
///   `152` and up to viewer-left temple `127`):
///   `[356, 454, 323, 361, 288, 397, 365, 379, 152, 150, 136, 172, 58, 132, 93, 234, 127]`
pub fn map_mediapipe_478_to_vision_76(
    points: &[(f64, f64)],
) -> Result<[TextureNormalizedPoint; 76], PortableInferenceError> {
    if points.len() < 468 {
        return Err(PortableInferenceError::InvalidLandmarkCount {
            actual: points.len(),
            minimum: 468,
        });
    }
    for &(x, y) in points.iter().take(468) {
        if !x.is_finite() || !y.is_finite() {
            return Err(PortableInferenceError::NonFiniteInput("mediapipe_landmark"));
        }
    }

    let pt = |idx: usize| -> TextureNormalizedPoint {
        let (x, y) = points[idx];
        TextureNormalizedPoint::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
    };
    let midpoint = |a: usize, b: usize| -> TextureNormalizedPoint {
        let pa = pt(a);
        let pb = pt(b);
        TextureNormalizedPoint::new(0.5 * (pa.x + pb.x), 0.5 * (pa.y + pb.y))
    };

    let has_iris = points.len() >= 478
        && points[468].0.is_finite()
        && points[468].1.is_finite()
        && points[473].0.is_finite()
        && points[473].1.is_finite();

    let mut out = [TextureNormalizedPoint::new(0.0, 0.0); 76];

    // 0..=6: viewer-left eye (subject right eye) + pupil center
    let eye_left_img = [33, 133, 163, 153, 160, 158];
    for (slot, idx) in out[0..6].iter_mut().zip(eye_left_img) {
        *slot = pt(idx);
    }
    out[6] = if has_iris { pt(468) } else { midpoint(33, 133) };

    // 7..=13: viewer-right eye (subject left eye) + pupil center
    let eye_right_img = [263, 362, 390, 380, 387, 385];
    for (slot, idx) in out[7..13].iter_mut().zip(eye_right_img) {
        *slot = pt(idx);
    }
    out[13] = if has_iris {
        pt(473)
    } else {
        midpoint(263, 362)
    };

    // 14..=19: viewer-left eyebrow
    const BROW_LEFT_IMG: [usize; 6] = [46, 52, 55, 107, 105, 70];
    for (slot, idx) in out[14..20].iter_mut().zip(BROW_LEFT_IMG) {
        *slot = pt(idx);
    }

    // 20..=25: viewer-right eyebrow
    const BROW_RIGHT_IMG: [usize; 6] = [276, 282, 285, 336, 334, 300];
    for (slot, idx) in out[20..26].iter_mut().zip(BROW_RIGHT_IMG) {
        *slot = pt(idx);
    }

    // 26..=39: outer lips (14 pts)
    const OUTER_LIPS: [usize; 14] = [
        61, 40, 37, 0, 267, 270, 409, 291, 375, 321, 405, 17, 181, 91,
    ];
    for (slot, idx) in out[26..40].iter_mut().zip(OUTER_LIPS) {
        *slot = pt(idx);
    }

    // 40..=45: inner lips (6 pts)
    const INNER_LIPS: [usize; 6] = [13, 14, 82, 312, 87, 317];
    for (slot, idx) in out[40..46].iter_mut().zip(INNER_LIPS) {
        *slot = pt(idx);
    }

    // 46..=58: nose (13 pts; 46 = bridge top, 47 = bridge mid)
    const NOSE: [usize; 13] = [168, 6, 197, 195, 5, 4, 1, 19, 94, 2, 98, 327, 48];
    for (slot, idx) in out[46..59].iter_mut().zip(NOSE) {
        *slot = pt(idx);
    }

    // 59..=75: jawline contour (17 pts; 59 = image-right temple, 67 = chin, 75 = image-left temple)
    const CONTOUR: [usize; 17] = [
        356, 454, 323, 361, 288, 397, 365, 379, 152, 150, 136, 172, 58, 132, 93, 234, 127,
    ];
    for (slot, idx) in out[59..76].iter_mut().zip(CONTOUR) {
        *slot = pt(idx);
    }

    Ok(out)
}

/// Prompt specification for an Apache-2.0 SAM / MobileSAM / SAM 2.1 decoder
/// targeting one anatomical accessory or facial feature (`teeth` or `glasses`).
#[derive(Debug, Clone, PartialEq)]
pub struct SamPromptRegion {
    /// Prompt bounding box in normalized upright coordinates `[0, 1]`.
    pub box_xyxy: [f64; 4],
    /// Positive foreground points in normalized upright coordinates.
    pub positive_points: Vec<TextureNormalizedPoint>,
    /// Negative background exclusion points in normalized upright coordinates.
    pub negative_points: Vec<TextureNormalizedPoint>,
}

/// Deterministic SAM prompts derived purely from 76-point face landmarks.
#[derive(Debug, Clone, PartialEq)]
pub struct SamFacePrompts {
    pub glasses: SamPromptRegion,
    pub teeth: Option<SamPromptRegion>,
}

/// Construct deterministic SAM prompts for `glasses` and `teeth` from 76-point
/// facial landmarks so Apache-2.0 SAM / MobileSAM / SAM 2.1 can segment both
/// regions without relying on non-commercial face-parsing datasets.
pub fn build_sam_prompts_from_landmarks_76(
    landmarks: &[TextureNormalizedPoint; 76],
    face_roi: TextureNormalizedRect,
) -> Result<SamFacePrompts, PortableInferenceError> {
    if !face_roi.is_valid() {
        return Err(PortableInferenceError::InvalidFaceRoi);
    }

    // Glasses region: covers both eye sockets, nasal bridge, and temple wings.
    let eye_and_brow_indices = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 46, 47, 59, 75,
    ];
    let mut gx0 = f64::INFINITY;
    let mut gy0 = f64::INFINITY;
    let mut gx1 = f64::NEG_INFINITY;
    let mut gy1 = f64::NEG_INFINITY;
    for idx in eye_and_brow_indices {
        let p = landmarks[idx];
        gx0 = gx0.min(p.x);
        gy0 = gy0.min(p.y);
        gx1 = gx1.max(p.x);
        gy1 = gy1.max(p.y);
    }
    let gw = (gx1 - gx0).max(face_roi.width * 0.25);
    let gh = (gy1 - gy0).max(face_roi.height * 0.12);
    let glasses_box = [
        (gx0 - gw * 0.12).clamp(0.0, 1.0),
        (gy0 - gh * 0.25).clamp(0.0, 1.0),
        (gx1 + gw * 0.12).clamp(0.0, 1.0),
        (gy1 + gh * 0.55).clamp(0.0, 1.0),
    ];
    let glasses = SamPromptRegion {
        box_xyxy: glasses_box,
        // Positive anchors: bridge between eyes and both eye centers.
        positive_points: vec![landmarks[46], landmarks[6], landmarks[13]],
        // Negative anchors: chin, outer mouth, and lower cheeks outside lenses.
        negative_points: vec![landmarks[67], landmarks[26], landmarks[33]],
    };

    // Teeth region: only emit when the inner lip opening is visibly separated.
    let inner_lips = &landmarks[40..=45];
    let outer_lips = &landmarks[26..=39];
    let mut tx0 = f64::INFINITY;
    let mut ty0 = f64::INFINITY;
    let mut tx1 = f64::NEG_INFINITY;
    let mut ty1 = f64::NEG_INFINITY;
    for p in inner_lips {
        tx0 = tx0.min(p.x);
        ty0 = ty0.min(p.y);
        tx1 = tx1.max(p.x);
        ty1 = ty1.max(p.y);
    }
    let mouth_w = outer_lips
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max)
        - outer_lips.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let inner_h = ty1 - ty0;
    let teeth = if mouth_w > 1e-4 && inner_h >= mouth_w * 0.06 {
        let cx = 0.5 * (tx0 + tx1);
        let cy = 0.5 * (ty0 + ty1);
        let pad_x = (tx1 - tx0) * 0.15;
        let pad_y = inner_h * 0.20;
        Some(SamPromptRegion {
            box_xyxy: [
                (tx0 - pad_x).clamp(0.0, 1.0),
                (ty0 - pad_y).clamp(0.0, 1.0),
                (tx1 + pad_x).clamp(0.0, 1.0),
                (ty1 + pad_y).clamp(0.0, 1.0),
            ],
            positive_points: vec![TextureNormalizedPoint::new(cx, cy)],
            negative_points: vec![landmarks[29], landmarks[37], landmarks[26], landmarks[33]],
        })
    } else {
        None
    };

    Ok(SamFacePrompts { glasses, teeth })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_photographic_styles::{resolve_apple_style_scene_type, AppleStyleSceneClass};

    #[test]
    fn backend_and_profile_parsing_cover_documented_values() {
        assert_eq!(
            "auto".parse::<InferenceBackendPreference>(),
            Ok(InferenceBackendPreference::Auto)
        );
        assert_eq!(
            "portable".parse::<InferenceBackendPreference>(),
            Ok(InferenceBackendPreference::Portable)
        );
        assert_eq!(
            "apple".parse::<InferenceBackendPreference>(),
            Ok(InferenceBackendPreference::Apple)
        );
        assert!("unknown".parse::<InferenceBackendPreference>().is_err());

        assert_eq!(
            "standard".parse::<PortableModelProfile>(),
            Ok(PortableModelProfile::Standard)
        );
        assert_eq!(
            "high-quality".parse::<PortableModelProfile>(),
            Ok(PortableModelProfile::HighQuality)
        );
        assert!("ultra".parse::<PortableModelProfile>().is_err());
    }

    #[test]
    fn siglip_calibration_resolves_strong_scenes_and_stays_neutral_on_ties() {
        let neutral = calibrate_siglip_scene_scores(SiglipSceneLogits {
            food: 0.12,
            sunset: 0.12,
            indoor: 0.12,
            outdoor: 0.12,
            neutral: Some(0.12),
        })
        .unwrap();
        let decision = resolve_apple_style_scene_type(neutral).unwrap();
        assert_eq!(decision.selected_class, None);

        let food = calibrate_siglip_scene_scores(SiglipSceneLogits {
            food: 0.24,
            sunset: 0.08,
            indoor: 0.11,
            outdoor: 0.07,
            neutral: Some(0.10),
        })
        .unwrap();
        let food_decision = resolve_apple_style_scene_type(food).unwrap();
        assert_eq!(
            food_decision.selected_class,
            Some(AppleStyleSceneClass::Food)
        );

        let outdoor = calibrate_siglip_scene_scores(SiglipSceneLogits {
            food: -4.0,
            sunset: -3.5,
            indoor: -3.0,
            outdoor: -0.5,
            neutral: Some(-2.5),
        })
        .unwrap();
        let outdoor_decision = resolve_apple_style_scene_type(outdoor).unwrap();
        assert_eq!(
            outdoor_decision.selected_class,
            Some(AppleStyleSceneClass::Outdoor)
        );
    }

    #[test]
    fn mediapipe_478_mapping_and_sam_prompts_preserve_anatomy() {
        let mut pts = vec![(0.5, 0.5); 478];
        pts[33] = (0.35, 0.44);
        pts[133] = (0.44, 0.44);
        pts[468] = (0.395, 0.44);
        pts[263] = (0.65, 0.44);
        pts[362] = (0.56, 0.44);
        pts[473] = (0.605, 0.44);
        pts[168] = (0.50, 0.43);
        pts[6] = (0.50, 0.47);
        pts[356] = (0.68, 0.44);
        pts[152] = (0.50, 0.66);
        pts[127] = (0.32, 0.44);
        // Open mouth
        pts[61] = (0.43, 0.58);
        pts[291] = (0.57, 0.58);
        pts[13] = (0.50, 0.57);
        pts[14] = (0.50, 0.60);
        pts[82] = (0.47, 0.575);
        pts[312] = (0.53, 0.575);
        pts[87] = (0.47, 0.595);
        pts[317] = (0.53, 0.595);

        let lm = map_mediapipe_478_to_vision_76(&pts).unwrap();
        assert!((lm[6].x - 0.395).abs() < 1e-9);
        assert!((lm[13].x - 0.605).abs() < 1e-9);
        assert!((lm[46].y - 0.43).abs() < 1e-9);
        assert!((lm[67].y - 0.66).abs() < 1e-9);
        assert!(lm[59].x > lm[75].x);

        let prompts = build_sam_prompts_from_landmarks_76(
            &lm,
            TextureNormalizedRect {
                x: 0.30,
                y: 0.30,
                width: 0.40,
                height: 0.40,
            },
        )
        .unwrap();
        assert!(prompts.glasses.box_xyxy[0] < prompts.glasses.box_xyxy[2]);
        assert!(prompts.teeth.is_some());

        // Short landmark list fails closed.
        assert!(map_mediapipe_478_to_vision_76(&pts[..100]).is_err());
    }
}
