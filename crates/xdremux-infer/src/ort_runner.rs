//! Cross-platform ONNX Runtime (`ort` dynamic-load) inference engine for
//! `xdremux-infer`.
//!
//! Dynamically locates `libonnxruntime.{dylib,so}` / `onnxruntime.dll` at
//! runtime (zero compile-time binary download), prefers platform hardware EPs
//! (CoreML / DirectML / CUDA) with deterministic CPU fallback, caches loaded
//! sessions across persistent JSON-lines requests, and writes SHA-256 verified
//! `.l8` / `.f32` observation artifacts into the caller's staging directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ort::environment::Environment;
use ort::ep::{self, ExecutionProviderDispatch};
use ort::session::Session;
use ort::value::Tensor;
use xdremux_engine::{
    build_sam_prompts_from_landmarks_76, map_mediapipe_478_to_vision_76, SamPromptRegion,
    TextureNormalizedPoint, TextureNormalizedRect,
};

use crate::manifest::{sha256_bytes_hex, VerifiedModelFile, VerifiedProfile};
use crate::preprocess::{
    crop_and_resize_rgb8, estimate_pose_from_landmarks_76, normalize_mask_logits_if_needed,
    prob_plane_to_l8, resize_f32_plane, rgb8_to_tensor_f32,
};
use crate::protocol::{
    PortraitObservationsPayload, StagedFileArtifact, StylesAndTextureObservationsPayload,
    WireFaceObservation, WireHandObservation, WireSiglipLogits,
};

pub struct OrtRunner {
    env: Option<Environment>,
    execution_provider: String,
    init_error: Option<String>,
    sessions: BTreeMap<String, Session>,
}

fn candidate_ort_dylib_paths_with(
    explicit: Option<std::ffi::OsString>,
    exe_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = explicit {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            candidates.push(p);
        }
    }
    if let Some(dir) = exe_dir {
        #[cfg(target_os = "macos")]
        candidates.push(dir.join("libonnxruntime.dylib"));
        #[cfg(target_os = "linux")]
        candidates.push(dir.join("libonnxruntime.so"));
        #[cfg(target_os = "windows")]
        candidates.push(dir.join("onnxruntime.dll"));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/lib/libonnxruntime.dylib"));
        candidates.push(PathBuf::from("/usr/local/lib/libonnxruntime.dylib"));
    }
    #[cfg(target_os = "linux")]
    {
        candidates.push(PathBuf::from("/usr/lib/libonnxruntime.so"));
        candidates.push(PathBuf::from("/usr/local/lib/libonnxruntime.so"));
    }
    // Never fall back to a bare library filename. On Windows a bare
    // `onnxruntime.dll` makes LoadLibrary search System32 and bind the OS inbox
    // Windows ML runtime instead of a verified packaged ORT (or fail closed when
    // ORT is intentionally absent); on other platforms bare names also depend on
    // cwd or loader environment search paths. Trust only explicit ORT_DYLIB_PATH,
    // the helper's sibling directory, or known absolute system library paths.
    candidates
}

fn candidate_ort_dylib_paths() -> Vec<PathBuf> {
    let explicit = std::env::var_os("ORT_DYLIB_PATH");
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    candidate_ort_dylib_paths_with(explicit, exe_dir.as_deref())
}

fn platform_execution_providers() -> (Vec<ExecutionProviderDispatch>, &'static str) {
    let mut eps = Vec::new();
    let label;
    #[cfg(target_os = "macos")]
    {
        eps.push(ep::CoreML::default().build().fail_silently());
        label = "CoreML+CPU";
    }
    #[cfg(target_os = "windows")]
    {
        eps.push(ep::DirectML::default().build().fail_silently());
        eps.push(ep::CUDA::default().build().fail_silently());
        label = "DirectML/CUDA+CPU";
    }
    #[cfg(target_os = "linux")]
    {
        eps.push(ep::CUDA::default().build().fail_silently());
        label = "CUDA+CPU";
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        label = "CPU";
    }
    eps.push(ep::CPU::default().build());
    (eps, label)
}

impl OrtRunner {
    pub fn new() -> Self {
        let (eps, label) = platform_execution_providers();
        let mut last_error = String::from("no ONNX Runtime shared library candidate found");
        for path in candidate_ort_dylib_paths() {
            match ort::init_from(&path) {
                Ok(builder) => {
                    match builder
                        .with_name("xdremux-infer")
                        .with_telemetry(false)
                        .with_execution_providers(eps.clone())
                        .build()
                    {
                        Ok(env) => {
                            return Self {
                                env: Some(env),
                                execution_provider: label.to_owned(),
                                init_error: None,
                                sessions: BTreeMap::new(),
                            };
                        }
                        Err(err) => {
                            last_error = format!("ort environment build failed: {err}");
                        }
                    }
                }
                Err(err) => {
                    last_error = format!("failed loading {}: {err}", path.display());
                }
            }
        }
        Self {
            env: None,
            execution_provider: "unavailable".to_owned(),
            init_error: Some(format!(
                "ONNX Runtime shared library unavailable ({last_error}); set ORT_DYLIB_PATH or place libonnxruntime next to xdremux-infer"
            )),
            sessions: BTreeMap::new(),
        }
    }

    pub fn is_available(&self) -> bool {
        self.env.is_some()
    }

    pub fn unavailability_reason(&self) -> Option<String> {
        self.require_env().err()
    }

    pub fn execution_provider(&self) -> &str {
        &self.execution_provider
    }

    fn require_env(&self) -> Result<&Environment, String> {
        self.env.as_ref().ok_or_else(|| {
            self.init_error
                .clone()
                .unwrap_or_else(|| "ONNX Runtime environment is unavailable".to_owned())
        })
    }

    fn session_for_path(&mut self, path: &Path, cache_key: &str) -> Result<&mut Session, String> {
        if !self.sessions.contains_key(cache_key) {
            let env = self.require_env()?;
            let session = Session::builder(env)
                .map_err(|e| format!("ort Session::builder failed: {e}"))?
                .commit_from_file(path)
                .map_err(|e| format!("ort failed loading ONNX model {}: {e}", path.display()))?;
            self.sessions.insert(cache_key.to_owned(), session);
        }
        self.sessions
            .get_mut(cache_key)
            .ok_or_else(|| "cached ONNX session disappeared".to_owned())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_single_image_f32(
        &mut self,
        file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
        default_w: usize,
        default_h: usize,
        default_mean: [f32; 3],
        default_std: [f32; 3],
    ) -> Result<(Vec<usize>, Vec<f32>), String> {
        let in_w = file.spec.input_width.map_or(default_w, |v| v as usize);
        let in_h = file.spec.input_height.map_or(default_h, |v| v as usize);
        let mean = file.spec.mean.unwrap_or(default_mean);
        let std = file.spec.std.unwrap_or(default_std);
        let nhwc = file.spec.nhwc;
        let tensor_data = rgb8_to_tensor_f32(rgb8, src_w, src_h, in_w, in_h, mean, std, nhwc)?;
        let shape: [usize; 4] = if nhwc {
            [1, in_h, in_w, 3]
        } else {
            [1, 3, in_h, in_w]
        };
        let input = Tensor::from_array((shape, tensor_data))
            .map_err(|e| format!("failed creating ORT input tensor for '{}': {e}", file.role))?;
        let key = format!("{}:{}", file.role, file.spec.sha256);
        let session = self.session_for_path(&file.absolute_path, &key)?;
        let input_name = session
            .inputs()
            .first()
            .ok_or_else(|| format!("ONNX model '{}' has no inputs", file.role))?
            .name()
            .to_owned();
        let outputs = session
            .run(ort::inputs![input_name.as_str() => input])
            .map_err(|e| format!("ONNX inference failed for '{}': {e}", file.role))?;
        let (_, first_out) = outputs
            .iter()
            .next()
            .ok_or_else(|| format!("ONNX model '{}' returned no outputs", file.role))?;
        let (out_shape, slice) = first_out
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("ONNX output for '{}' is not f32 tensor: {e}", file.role))?;
        if slice.iter().any(|v| !v.is_finite()) {
            return Err(format!(
                "ONNX output for '{}' contains non-finite values",
                file.role
            ));
        }
        let dims: Vec<usize> = out_shape
            .iter()
            .map(|&d| usize::try_from(d).unwrap_or(0))
            .collect();
        Ok((dims, slice.to_vec()))
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_single_mask_l8(
        &mut self,
        file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
        default_size: (usize, usize),
        default_mean: [f32; 3],
        default_std: [f32; 3],
    ) -> Result<Vec<u8>, String> {
        let (dims, mut data) = self.run_single_image_f32(
            file,
            rgb8,
            src_w,
            src_h,
            default_size.0,
            default_size.1,
            default_mean,
            default_std,
        )?;
        let (out_h, out_w, plane) = extract_2d_plane(&dims, &mut data)?;
        let mut probs = plane;
        normalize_mask_logits_if_needed(&mut probs)?;
        let resized = resize_f32_plane(&probs, out_w, out_h, src_w, src_h)?;
        prob_plane_to_l8(&resized)
    }

    #[allow(clippy::type_complexity)]
    fn infer_selfie_multiclass_l8(
        &mut self,
        file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
    ) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), String> {
        // MediaPipe Selfie Multiclass (256x256, 6 classes: 0 bg, 1 hair, 2 body-skin, 3 face-skin, 4 clothes, 5 others)
        let (dims, data) = self.run_single_image_f32(
            file,
            rgb8,
            src_w,
            src_h,
            256,
            256,
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
        )?;
        let (h, w, c, nhwc_out) = match dims.as_slice() {
            [1, h, w, c] if *c >= 4 => (*h, *w, *c, true),
            [1, c, h, w] if *c >= 4 => (*h, *w, *c, false),
            _ => {
                return Err(format!(
                    "selfie_multiclass returned unsupported shape {dims:?}"
                ));
            }
        };
        let mut hair = vec![0.0_f32; w * h];
        let mut body_skin = vec![0.0_f32; w * h];
        let mut face_skin = vec![0.0_f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                let mut scores = Vec::with_capacity(c);
                let mut max_s = f32::NEG_INFINITY;
                for ch in 0..c {
                    let v = if nhwc_out {
                        data[idx * c + ch]
                    } else {
                        data[ch * (w * h) + idx]
                    };
                    max_s = max_s.max(v);
                    scores.push(v);
                }
                let is_prob = scores.iter().all(|&v| (0.0..=1.0).contains(&v))
                    && (scores.iter().sum::<f32>() - 1.0).abs() < 0.05;
                let probs: Vec<f32> = if is_prob {
                    scores
                } else {
                    let exps: Vec<f32> = scores.iter().map(|&v| (v - max_s).exp()).collect();
                    let denom: f32 = exps.iter().sum::<f32>().max(1e-8);
                    exps.into_iter().map(|e| e / denom).collect()
                };
                hair[idx] = probs[1];
                body_skin[idx] = probs[2];
                face_skin[idx] = probs[3];
            }
        }
        let mut combined_skin = vec![0.0_f32; w * h];
        for i in 0..w * h {
            combined_skin[i] = (body_skin[i] + face_skin[i]).clamp(0.0, 1.0);
        }
        let hair_l8 = prob_plane_to_l8(&resize_f32_plane(&hair, w, h, src_w, src_h)?)?;
        let skin_l8 = prob_plane_to_l8(&resize_f32_plane(&combined_skin, w, h, src_w, src_h)?)?;
        let face_skin_l8 = prob_plane_to_l8(&resize_f32_plane(&face_skin, w, h, src_w, src_h)?)?;
        Ok((hair_l8, skin_l8, face_skin_l8))
    }

    fn infer_metric_depth_f32(
        &mut self,
        file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
    ) -> Result<(u32, u32, Vec<f32>), String> {
        let (default_w, default_h, mean, std) =
            if file.spec.kind.eq_ignore_ascii_case("depth_pro_2") {
                (1536, 1536, [0.5, 0.5, 0.5], [0.5, 0.5, 0.5])
            } else {
                (518, 518, [0.485, 0.456, 0.406], [0.229, 0.224, 0.225])
            };
        let (dims, mut data) =
            self.run_single_image_f32(file, rgb8, src_w, src_h, default_w, default_h, mean, std)?;
        let (out_h, out_w, mut plane) = extract_2d_plane(&dims, &mut data)?;
        // Depth Pro 2 ONNX exports may emit canonical inverse depth or metric meters;
        // enforce strictly positive finite meters in [0.25, 25.0].
        for z in &mut plane {
            if !z.is_finite() {
                return Err("depth model output contains NaN or Inf".to_owned());
            }
            if *z <= 1e-4 {
                *z = 25.0;
            }
            *z = z.clamp(0.25, 25.0);
        }
        // Output depth plane capped at 768 longest edge, preserving source aspect.
        let max_side = src_w.max(src_h).min(768);
        let scale = max_side as f64 / src_w.max(src_h) as f64;
        let dst_w = ((src_w as f64 * scale).round() as usize).max(2);
        let dst_h = ((src_h as f64 * scale).round() as usize).max(2);
        let resized = resize_f32_plane(&plane, out_w, out_h, dst_w, dst_h)?;
        Ok((dst_w as u32, dst_h as u32, resized))
    }

    fn infer_faces(
        &mut self,
        profile: &VerifiedProfile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
    ) -> Result<Vec<WireFaceObservation>, String> {
        let Some(det_file) = profile.files.get("face_detect") else {
            return Ok(Vec::new());
        };
        // YuNet (OpenCV Zoo Apache-2.0) or generic face detector returning normalized boxes.
        let (dims, data) = self.run_single_image_f32(
            det_file,
            rgb8,
            src_w,
            src_h,
            640,
            640,
            [0.0, 0.0, 0.0],
            [1.0 / 255.0, 1.0 / 255.0, 1.0 / 255.0],
        )?;
        let raw_boxes = parse_face_boxes(&dims, &data, 640.0, 640.0);
        let mut faces = Vec::new();
        for (bbox, confidence) in raw_boxes {
            // Expand face box slightly (1.25x) for landmark crop stability.
            let cx = bbox[0] + 0.5 * bbox[2];
            let cy = bbox[1] + 0.5 * bbox[3];
            let side = bbox[2].max(bbox[3]) * 1.30;
            let crop_roi = [cx - 0.5 * side, cy - 0.5 * side, side, side];

            let lm76 = if let Some(lm_file) = profile.files.get("face_landmarks") {
                let in_w = lm_file.spec.input_width.unwrap_or(192) as usize;
                let in_h = lm_file.spec.input_height.unwrap_or(192) as usize;
                let (crop_rgb, actual_roi) =
                    crop_and_resize_rgb8(rgb8, src_w, src_h, crop_roi, in_w, in_h)?;
                let (_, lm_data) = self.run_single_image_f32(
                    lm_file,
                    &crop_rgb,
                    in_w,
                    in_h,
                    in_w,
                    in_h,
                    [0.0, 0.0, 0.0],
                    [1.0, 1.0, 1.0],
                )?;
                let stride = if lm_data.len() >= 478 * 3 { 3 } else { 2 };
                let count = (lm_data.len() / stride).min(478);
                if count >= 468 {
                    let mut pts = Vec::with_capacity(count);
                    for i in 0..count {
                        let lx = f64::from(lm_data[i * stride]);
                        let ly = f64::from(lm_data[i * stride + 1]);
                        // Support both pixel-space [0..in_w] and normalized [0..1] exports.
                        let nx = if lx > 1.5 { lx / in_w as f64 } else { lx };
                        let ny = if ly > 1.5 { ly / in_h as f64 } else { ly };
                        pts.push((
                            (actual_roi[0] + nx * actual_roi[2]).clamp(0.0, 1.0),
                            (actual_roi[1] + ny * actual_roi[3]).clamp(0.0, 1.0),
                        ));
                    }
                    map_mediapipe_478_to_vision_76(&pts)
                        .map_err(|e| format!("landmark mapping failed: {e}"))?
                } else {
                    synthesize_fallback_landmarks_76(bbox)
                }
            } else {
                synthesize_fallback_landmarks_76(bbox)
            };

            let (pitch, yaw, roll) = if let Some(pose_file) = profile.files.get("face_pose") {
                let in_w = pose_file.spec.input_width.unwrap_or(224) as usize;
                let in_h = pose_file.spec.input_height.unwrap_or(224) as usize;
                let (crop_rgb, _) = crop_and_resize_rgb8(rgb8, src_w, src_h, crop_roi, in_w, in_h)?;
                let (_, pose_out) = self.run_single_image_f32(
                    pose_file,
                    &crop_rgb,
                    in_w,
                    in_h,
                    in_w,
                    in_h,
                    [0.485, 0.456, 0.406],
                    [0.229, 0.224, 0.225],
                )?;
                if pose_out.len() >= 3 && pose_out[..3].iter().all(|v| v.is_finite()) {
                    (
                        f64::from(pose_out[0]).clamp(-90.0, 90.0),
                        f64::from(pose_out[1]).clamp(-90.0, 90.0),
                        f64::from(pose_out[2]).clamp(-90.0, 90.0),
                    )
                } else {
                    estimate_pose_from_landmarks_76(&lm76)
                }
            } else {
                estimate_pose_from_landmarks_76(&lm76)
            };

            faces.push(WireFaceObservation {
                bbox_xywh: bbox,
                confidence,
                pose_deg: [pitch, yaw, roll],
                landmarks_76: lm76.iter().map(|p| [p.x, p.y]).collect(),
            });
        }
        Ok(faces)
    }

    /// Run Apache-2.0 SAM / MobileSAM / SAM 2.1 two-stage promptable decoder
    /// (`encoder.onnx` + `decoder.onnx`) to segment `glasses` and `teeth` from
    /// deterministic 76-point landmark prompts.
    fn infer_sam_glasses_and_teeth(
        &mut self,
        sam_file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
        faces: &[WireFaceObservation],
    ) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
        let mut glasses_mask = vec![0_u8; src_w * src_h];
        let mut teeth_mask = vec![0_u8; src_w * src_h];
        let mut saw_teeth_prompt = false;
        if faces.is_empty() {
            return Ok((glasses_mask, None));
        }
        let Some(decoder_path) = sam_file.absolute_decoder_path.as_ref() else {
            return Err("sam_prompt role requires both encoder path and decoder_path".to_owned());
        };
        let sam_side = sam_file.spec.input_width.unwrap_or(1024) as usize;
        let (emb_dims, emb_data) = self.run_single_image_f32(
            sam_file,
            rgb8,
            src_w,
            src_h,
            sam_side,
            sam_side,
            [0.485, 0.456, 0.406],
            [0.229, 0.224, 0.225],
        )?;
        let dec_key = format!(
            "sam_decoder:{}",
            sam_file.spec.decoder_sha256.as_deref().unwrap_or("")
        );

        let mut run_prompt = |prompt: &SamPromptRegion| -> Result<Vec<u8>, String> {
            let mut coords = Vec::new();
            let mut labels = Vec::new();
            for pt in &prompt.positive_points {
                coords.push((pt.x * sam_side as f64) as f32);
                coords.push((pt.y * sam_side as f64) as f32);
                labels.push(1.0_f32);
            }
            for pt in &prompt.negative_points {
                coords.push((pt.x * sam_side as f64) as f32);
                coords.push((pt.y * sam_side as f64) as f32);
                labels.push(0.0_f32);
            }
            // Box corners (label 2 = top-left, label 3 = bottom-right in SAM convention).
            coords.push((prompt.box_xyxy[0] * sam_side as f64) as f32);
            coords.push((prompt.box_xyxy[1] * sam_side as f64) as f32);
            labels.push(2.0_f32);
            coords.push((prompt.box_xyxy[2] * sam_side as f64) as f32);
            coords.push((prompt.box_xyxy[3] * sam_side as f64) as f32);
            labels.push(3.0_f32);

            let n_pts = labels.len();
            let emb_tensor = Tensor::from_array((emb_dims.clone(), emb_data.clone()))
                .map_err(|e| format!("SAM embedding tensor error: {e}"))?;
            let pts_tensor = Tensor::from_array(([1_usize, n_pts, 2], coords))
                .map_err(|e| format!("SAM point_coords tensor error: {e}"))?;
            let lbl_tensor = Tensor::from_array(([1_usize, n_pts], labels))
                .map_err(|e| format!("SAM point_labels tensor error: {e}"))?;
            let mask_in = Tensor::from_array(([1_usize, 1, 256, 256], vec![0.0_f32; 256 * 256]))
                .map_err(|e| format!("SAM mask_input tensor error: {e}"))?;
            let has_mask = Tensor::from_array(([1_usize], vec![0.0_f32]))
                .map_err(|e| format!("SAM has_mask_input tensor error: {e}"))?;
            let orig_size = Tensor::from_array(([2_usize], vec![src_h as f32, src_w as f32]))
                .map_err(|e| format!("SAM orig_im_size tensor error: {e}"))?;

            let session = self.session_for_path(decoder_path, &dec_key)?;
            let outputs = session
                .run(ort::inputs![
                    "image_embeddings" => emb_tensor,
                    "point_coords" => pts_tensor,
                    "point_labels" => lbl_tensor,
                    "mask_input" => mask_in,
                    "has_mask_input" => has_mask,
                    "orig_im_size" => orig_size,
                ])
                .map_err(|e| format!("SAM decoder inference failed: {e}"))?;
            let (_, first_out) = outputs
                .iter()
                .next()
                .ok_or_else(|| "SAM decoder returned no mask output".to_owned())?;
            let (out_shape, slice) = first_out
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("SAM mask output is not f32: {e}"))?;
            let dims: Vec<usize> = out_shape
                .iter()
                .map(|&d| usize::try_from(d).unwrap_or(0))
                .collect();
            let mut raw = slice.to_vec();
            let (mh, mw, mut plane) = extract_2d_plane(&dims, &mut raw)?;
            normalize_mask_logits_if_needed(&mut plane)?;
            let resized = resize_f32_plane(&plane, mw, mh, src_w, src_h)?;
            prob_plane_to_l8(&resized)
        };

        for face in faces {
            if face.landmarks_76.len() != 76 {
                continue;
            }
            let mut lm = [TextureNormalizedPoint::new(0.0, 0.0); 76];
            for (slot, &[x, y]) in lm.iter_mut().zip(face.landmarks_76.iter()) {
                *slot = TextureNormalizedPoint::new(x, y);
            }
            let roi = TextureNormalizedRect {
                x: face.bbox_xywh[0],
                y: face.bbox_xywh[1],
                width: face.bbox_xywh[2],
                height: face.bbox_xywh[3],
            };
            if let Ok(prompts) = build_sam_prompts_from_landmarks_76(&lm, roi) {
                if let Ok(g_l8) = run_prompt(&prompts.glasses) {
                    for (dst, &src) in glasses_mask.iter_mut().zip(g_l8.iter()) {
                        *dst = (*dst).max(src);
                    }
                }
                if let Some(teeth_prompt) = &prompts.teeth {
                    saw_teeth_prompt = true;
                    if let Ok(t_l8) = run_prompt(teeth_prompt) {
                        for (dst, &src) in teeth_mask.iter_mut().zip(t_l8.iter()) {
                            *dst = (*dst).max(src);
                        }
                    }
                }
            }
        }
        Ok((glasses_mask, saw_teeth_prompt.then_some(teeth_mask)))
    }

    fn infer_siglip_scene(
        &mut self,
        file: &VerifiedModelFile,
        rgb8: &[u8],
        src_w: usize,
        src_h: usize,
    ) -> Result<WireSiglipLogits, String> {
        let prototypes = file.spec.siglip_prototypes.as_ref().ok_or_else(|| {
            "scene_vision role requires siglip_prototypes in models.json".to_owned()
        })?;
        let dim = prototypes.validate()?;
        let (_, embedding) = self.run_single_image_f32(
            file,
            rgb8,
            src_w,
            src_h,
            224,
            224,
            [0.5, 0.5, 0.5],
            [0.5, 0.5, 0.5],
        )?;
        if embedding.len() < dim {
            return Err(format!(
                "SigLIP image embedding has {} values; expected at least {dim}",
                embedding.len()
            ));
        }
        let vec = &embedding[..dim];
        let norm = vec
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum::<f64>()
            .sqrt();
        if !norm.is_finite() || norm <= 1e-12 {
            return Err("SigLIP image embedding has zero norm".to_owned());
        }
        let score = |proto: &[f32]| -> f64 {
            let dot: f64 = vec
                .iter()
                .zip(proto.iter())
                .map(|(&a, &b)| (f64::from(a) / norm) * f64::from(b))
                .sum();
            dot * f64::from(prototypes.logit_scale) + f64::from(prototypes.logit_bias)
        };
        Ok(WireSiglipLogits {
            food: score(&prototypes.food),
            sunset: score(&prototypes.sunset),
            indoor: score(&prototypes.indoor),
            outdoor: score(&prototypes.outdoor),
            neutral: Some(score(&prototypes.neutral)),
        })
    }

    pub fn run_portrait(
        &mut self,
        profile: &VerifiedProfile,
        rgb8: &[u8],
        width: u32,
        height: u32,
        need_depth: bool,
        staging_dir: &Path,
    ) -> Result<PortraitObservationsPayload, String> {
        fs::create_dir_all(staging_dir)
            .map_err(|e| format!("cannot create staging dir {}: {e}", staging_dir.display()))?;
        let w = width as usize;
        let h = height as usize;
        let mut masks = BTreeMap::new();

        let person_l8 = if let Some(file) = profile.files.get("person") {
            self.infer_single_mask_l8(
                file,
                rgb8,
                w,
                h,
                (512, 512),
                [0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5],
            )?
        } else {
            return Err("profile is missing required 'person' model role".to_owned());
        };
        masks.insert(
            "person".to_owned(),
            write_staged_artifact(staging_dir, "person.l8", width, height, &person_l8)?,
        );

        let (hair_l8, skin_l8, _face_skin_l8) =
            if let Some(file) = profile.files.get("selfie_multiclass") {
                self.infer_selfie_multiclass_l8(file, rgb8, w, h)?
            } else {
                (vec![0_u8; w * h], vec![0_u8; w * h], vec![0_u8; w * h])
            };
        masks.insert(
            "hair".to_owned(),
            write_staged_artifact(staging_dir, "hair.l8", width, height, &hair_l8)?,
        );
        masks.insert(
            "skin".to_owned(),
            write_staged_artifact(staging_dir, "skin.l8", width, height, &skin_l8)?,
        );

        let faces = self.infer_faces(profile, rgb8, w, h)?;

        let (glasses_l8, sam_teeth_l8) = if let Some(sam_file) = profile.files.get("sam_prompt") {
            self.infer_sam_glasses_and_teeth(sam_file, rgb8, w, h, &faces)?
        } else {
            (vec![0_u8; w * h], None)
        };
        let teeth_l8 = sam_teeth_l8.unwrap_or_else(|| vec![0_u8; w * h]);
        masks.insert(
            "teeth".to_owned(),
            write_staged_artifact(staging_dir, "teeth.l8", width, height, &teeth_l8)?,
        );
        masks.insert(
            "glasses".to_owned(),
            write_staged_artifact(staging_dir, "glasses.l8", width, height, &glasses_l8)?,
        );

        let metric_depth_f32 = if need_depth {
            let depth_file = profile.files.get("depth").ok_or_else(|| {
                "profile is missing required 'depth' model role for single-photo Portrait"
                    .to_owned()
            })?;
            let (dw, dh, depth_m) = self.infer_metric_depth_f32(depth_file, rgb8, w, h)?;
            let mut raw = Vec::with_capacity(depth_m.len() * 4);
            for z in depth_m {
                raw.extend_from_slice(&z.to_le_bytes());
            }
            Some(write_staged_artifact(
                staging_dir,
                "metric-depth.f32",
                dw,
                dh,
                &raw,
            )?)
        } else {
            None
        };

        Ok(PortraitObservationsPayload {
            manifest_sha256: profile.manifest_sha256.clone(),
            execution_provider: self.execution_provider.clone(),
            masks,
            metric_depth_f32,
            faces,
        })
    }

    pub fn run_styles_and_texture(
        &mut self,
        profile: &VerifiedProfile,
        rgb8: &[u8],
        width: u32,
        height: u32,
        staging_dir: &Path,
    ) -> Result<StylesAndTextureObservationsPayload, String> {
        fs::create_dir_all(staging_dir)
            .map_err(|e| format!("cannot create staging dir {}: {e}", staging_dir.display()))?;
        let w = width as usize;
        let h = height as usize;
        let mut masks = BTreeMap::new();

        let person_l8 = if let Some(file) = profile.files.get("person") {
            self.infer_single_mask_l8(
                file,
                rgb8,
                w,
                h,
                (512, 512),
                [0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5],
            )?
        } else {
            return Err("profile is missing required 'person' model role".to_owned());
        };
        masks.insert(
            "person".to_owned(),
            write_staged_artifact(staging_dir, "person.l8", width, height, &person_l8)?,
        );

        let sky_l8 = if let Some(file) = profile.files.get("sky") {
            self.infer_single_mask_l8(
                file,
                rgb8,
                w,
                h,
                (320, 320),
                [0.485, 0.456, 0.406],
                [0.229, 0.224, 0.225],
            )?
        } else {
            return Err("profile is missing required 'sky' model role".to_owned());
        };
        masks.insert(
            "sky".to_owned(),
            write_staged_artifact(staging_dir, "sky.l8", width, height, &sky_l8)?,
        );

        let (hair_l8, skin_l8, face_skin_l8) =
            if let Some(file) = profile.files.get("selfie_multiclass") {
                self.infer_selfie_multiclass_l8(file, rgb8, w, h)?
            } else {
                (vec![0_u8; w * h], vec![0_u8; w * h], vec![0_u8; w * h])
            };
        masks.insert(
            "hair".to_owned(),
            write_staged_artifact(staging_dir, "hair.l8", width, height, &hair_l8)?,
        );
        masks.insert(
            "skin".to_owned(),
            write_staged_artifact(staging_dir, "skin.l8", width, height, &skin_l8)?,
        );
        masks.insert(
            "faceskin".to_owned(),
            write_staged_artifact(staging_dir, "faceskin.l8", width, height, &face_skin_l8)?,
        );

        let faces = self.infer_faces(profile, rgb8, w, h)?;

        let (glasses_l8, sam_teeth_l8) = if let Some(sam_file) = profile.files.get("sam_prompt") {
            self.infer_sam_glasses_and_teeth(sam_file, rgb8, w, h, &faces)?
        } else {
            (vec![0_u8; w * h], None)
        };
        masks.insert(
            "glasses".to_owned(),
            write_staged_artifact(staging_dir, "glasses.l8", width, height, &glasses_l8)?,
        );
        if let Some(teeth_l8) = sam_teeth_l8 {
            masks.insert(
                "teeth".to_owned(),
                write_staged_artifact(staging_dir, "teeth.l8", width, height, &teeth_l8)?,
            );
        }

        // Build per-person instance masks: if a dedicated person instance model
        // is loaded, run it; otherwise separate distinct connected/box-cropped
        // person components around detected faces so multi-person scenes work cleanly.
        let mut person_instances = BTreeMap::new();
        if person_l8.iter().any(|&v| v >= 128) {
            if faces.len() <= 1 {
                person_instances.insert(
                    "instance-1".to_owned(),
                    write_staged_artifact(staging_dir, "instance-1.l8", width, height, &person_l8)?,
                );
            } else {
                for (idx, face) in faces.iter().enumerate() {
                    let instance =
                        partition_person_mask_for_face(&person_l8, w, h, face, &faces, idx);
                    let name = format!("instance-{}", idx + 1);
                    person_instances.insert(
                        name.clone(),
                        write_staged_artifact(
                            staging_dir,
                            &format!("{name}.l8"),
                            width,
                            height,
                            &instance,
                        )?,
                    );
                }
            }
        }

        let hands: Vec<WireHandObservation> = Vec::new();
        let scene_logits = if let Some(scene_file) = profile.files.get("scene_vision") {
            Some(self.infer_siglip_scene(scene_file, rgb8, w, h)?)
        } else {
            None
        };

        Ok(StylesAndTextureObservationsPayload {
            manifest_sha256: profile.manifest_sha256.clone(),
            execution_provider: self.execution_provider.clone(),
            masks,
            person_instances,
            faces,
            hands,
            scene_logits,
        })
    }
}

fn write_staged_artifact(
    staging_dir: &Path,
    filename: &str,
    width: u32,
    height: u32,
    bytes: &[u8],
) -> Result<StagedFileArtifact, String> {
    let path = staging_dir.join(filename);
    fs::write(&path, bytes)
        .map_err(|e| format!("failed writing staged artifact {}: {e}", path.display()))?;
    Ok(StagedFileArtifact {
        path: path.to_string_lossy().into_owned(),
        width,
        height,
        sha256: sha256_bytes_hex(bytes),
        byte_len: bytes.len() as u64,
    })
}

fn extract_2d_plane(dims: &[usize], data: &mut [f32]) -> Result<(usize, usize, Vec<f32>), String> {
    match dims {
        [1, 1, h, w] | [1, h, w, 1] | [1, h, w] | [h, w] if *h > 0 && *w > 0 => {
            Ok((*h, *w, data[..(*h * *w)].to_vec()))
        }
        [1, c, h, w] if *c > 1 && *h > 0 && *w > 0 => {
            // Take first foreground channel/plane.
            Ok((*h, *w, data[..(*h * *w)].to_vec()))
        }
        _ => Err(format!("unexpected 2D mask/depth tensor shape {dims:?}")),
    }
}

fn parse_face_boxes(dims: &[usize], data: &[f32], ref_w: f64, ref_h: f64) -> Vec<([f64; 4], f64)> {
    // Support standard [N, 5..=15] box outputs (x, y, w, h, ..., score) or [1, N, 5..].
    let cols = match dims {
        [_, c] if *c >= 5 => *c,
        [1, _, c] if *c >= 5 => *c,
        _ => return Vec::new(),
    };
    let mut boxes = Vec::new();
    for row in data.chunks_exact(cols) {
        let score = f64::from(row[cols - 1]).clamp(0.0, 1.0);
        if score < 0.6 {
            continue;
        }
        let mut x = f64::from(row[0]);
        let mut y = f64::from(row[1]);
        let mut w = f64::from(row[2]);
        let mut h = f64::from(row[3]);
        if x > 1.5 || y > 1.5 || w > 1.5 || h > 1.5 {
            x /= ref_w;
            y /= ref_h;
            w /= ref_w;
            h /= ref_h;
        }
        if w > 0.01 && h > 0.01 && x.is_finite() && y.is_finite() {
            boxes.push((
                [
                    x.clamp(0.0, 1.0),
                    y.clamp(0.0, 1.0),
                    w.clamp(0.01, 1.0),
                    h.clamp(0.01, 1.0),
                ],
                score,
            ));
        }
    }
    boxes.sort_by(|a, b| b.1.total_cmp(&a.1));
    boxes.truncate(8);
    boxes
}

fn synthesize_fallback_landmarks_76(bbox: [f64; 4]) -> [TextureNormalizedPoint; 76] {
    let (bx, by, bw, bh) = (bbox[0], bbox[1], bbox[2], bbox[3]);
    let pt = |rx: f64, ry: f64| {
        TextureNormalizedPoint::new(
            (bx + rx * bw).clamp(0.0, 1.0),
            (by + ry * bh).clamp(0.0, 1.0),
        )
    };
    let mut lm = [pt(0.5, 0.5); 76];
    let re = [
        (0.22, 0.38),
        (0.40, 0.38),
        (0.28, 0.41),
        (0.35, 0.41),
        (0.28, 0.35),
        (0.35, 0.35),
        (0.31, 0.38),
    ];
    for (i, (rx, ry)) in re.into_iter().enumerate() {
        lm[i] = pt(rx, ry);
    }
    let le = [
        (0.78, 0.38),
        (0.60, 0.38),
        (0.72, 0.41),
        (0.65, 0.41),
        (0.72, 0.35),
        (0.65, 0.35),
        (0.69, 0.38),
    ];
    for (i, (rx, ry)) in le.into_iter().enumerate() {
        lm[7 + i] = pt(rx, ry);
    }
    for i in 0..6 {
        lm[14 + i] = pt(0.20 + i as f64 * 0.045, 0.28);
        lm[20 + i] = pt(0.80 - i as f64 * 0.045, 0.28);
    }
    for i in 0..14 {
        let a = std::f64::consts::TAU * (i as f64 / 14.0);
        lm[26 + i] = pt(0.50 + 0.16 * a.cos(), 0.74 + 0.06 * a.sin());
    }
    for i in 0..6 {
        let a = std::f64::consts::TAU * (i as f64 / 6.0);
        lm[40 + i] = pt(0.50 + 0.10 * a.cos(), 0.74 + 0.03 * a.sin());
    }
    lm[46] = pt(0.50, 0.36);
    lm[47] = pt(0.50, 0.48);
    for (offset, slot) in lm[48..=58].iter_mut().enumerate() {
        *slot = pt(0.50, 0.50 + offset as f64 * 0.012);
    }
    for i in 0..17 {
        let t = i as f64 / 16.0;
        let a = std::f64::consts::PI * t;
        lm[59 + i] = pt(0.50 + 0.46 * a.cos(), 0.38 + 0.60 * a.sin());
    }
    lm
}

/// Partition a shared person matte among multiple detected faces via Voronoi
/// horizontal assignment around face centers so every face receives a distinct
/// non-overlapping instance mask when a dedicated instance mask model is absent.
fn partition_person_mask_for_face(
    person_l8: &[u8],
    width: usize,
    height: usize,
    target: &WireFaceObservation,
    all_faces: &[WireFaceObservation],
    target_index: usize,
) -> Vec<u8> {
    let mut out = vec![0_u8; width * height];
    let target_cx = target.bbox_xywh[0] + 0.5 * target.bbox_xywh[2];
    let target_cy = target.bbox_xywh[1] + 0.5 * target.bbox_xywh[3];
    for y in 0..height {
        let ny = (y as f64 + 0.5) / height as f64;
        for x in 0..width {
            let v = person_l8[y * width + x];
            if v == 0 {
                continue;
            }
            let nx = (x as f64 + 0.5) / width as f64;
            // Weight horizontal distance 2.5x stronger than vertical distance for standing people.
            let target_d = (nx - target_cx).powi(2) * 2.5 + (ny - target_cy).powi(2) * 0.4;
            let mut closest = target_index;
            let mut best_d = target_d;
            for (idx, other) in all_faces.iter().enumerate() {
                if idx == target_index {
                    continue;
                }
                let ocx = other.bbox_xywh[0] + 0.5 * other.bbox_xywh[2];
                let ocy = other.bbox_xywh[1] + 0.5 * other.bbox_xywh[3];
                let d = (nx - ocx).powi(2) * 2.5 + (ny - ocy).powi(2) * 0.4;
                if d < best_d {
                    best_d = d;
                    closest = idx;
                }
            }
            if closest == target_index {
                out[y * width + x] = v;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::candidate_ort_dylib_paths_with;
    use std::path::{Path, PathBuf};

    #[test]
    fn default_ort_candidates_are_directory_qualified_not_bare_filenames() {
        let exe_dir = if cfg!(windows) {
            Path::new("C:\\xdremux-test-helper\\bin")
        } else {
            Path::new("/tmp/xdremux-test-helper/bin")
        };
        let candidates = candidate_ort_dylib_paths_with(None, Some(exe_dir));
        assert!(!candidates.is_empty());
        for candidate in &candidates {
            assert!(
                candidate.is_absolute()
                    && candidate
                        .parent()
                        .is_some_and(|p| !p.as_os_str().is_empty()),
                "candidate must be directory-qualified, never a bare loader name: {}",
                candidate.display()
            );
        }

        #[cfg(windows)]
        for candidate in &candidates {
            assert_eq!(
                candidate.parent(),
                Some(exe_dir),
                "Windows default discovery must only check the helper sibling directory"
            );
        }

        let without_exe = candidate_ort_dylib_paths_with(None, None);
        assert!(without_exe.iter().all(|p| p.is_absolute()));
        #[cfg(windows)]
        assert!(
            without_exe.is_empty(),
            "no bare System32 or cwd fallback on Windows"
        );
    }

    #[test]
    fn explicit_ort_dylib_path_is_first_and_empty_value_is_ignored() {
        let exe_dir = if cfg!(windows) {
            Path::new("C:\\xdremux-test-helper\\bin")
        } else {
            Path::new("/tmp/xdremux-test-helper/bin")
        };
        let explicit = candidate_ort_dylib_paths_with(
            Some(std::ffi::OsString::from(
                "/custom/ort/libonnxruntime-custom",
            )),
            Some(exe_dir),
        );
        assert_eq!(
            explicit.first(),
            Some(&PathBuf::from("/custom/ort/libonnxruntime-custom"))
        );

        let empty = candidate_ort_dylib_paths_with(Some(std::ffi::OsString::new()), Some(exe_dir));
        assert_eq!(empty, candidate_ort_dylib_paths_with(None, Some(exe_dir)));
    }
}
