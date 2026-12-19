//! Versioned JSON-lines IPC wire protocol between `xdremux-runtime` and the
//! standalone `xdremux-infer` ONNX Runtime process.
//!
//! `xdremux-infer` returns raw observations and SHA-256-verified staged binary
//! planes only. All product policy, camera calibration, focus decisions, and
//! HEIF assembly remain exclusively in `xdremux-engine` and `xdremux-runtime`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const INFER_PROTOCOL_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
pub enum InferRequest {
    Capabilities {
        models_dir: String,
        profile: String,
        #[serde(default)]
        allow_research_models: bool,
    },
    InferPortrait {
        models_dir: String,
        profile: String,
        #[serde(default)]
        allow_research_models: bool,
        rgb8_path: String,
        width: u32,
        height: u32,
        need_depth: bool,
        staging_dir: String,
    },
    InferStylesAndTexture {
        models_dir: String,
        profile: String,
        #[serde(default)]
        allow_research_models: bool,
        rgb8_path: String,
        width: u32,
        height: u32,
        staging_dir: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagedFileArtifact {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub sha256: String,
    pub byte_len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireFaceObservation {
    /// Upright normalized `[x, y, width, height]` face bounding box.
    pub bbox_xywh: [f64; 4],
    pub confidence: f64,
    /// Signed Euler pose in degrees (`[pitch, yaw, roll]`).
    pub pose_deg: [f64; 3],
    /// 76-point landmarks in `faceLandmarkType = 1` ordering (`[x, y]` normalized).
    pub landmarks_76: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireHandObservation {
    pub points_xy: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireSiglipLogits {
    pub food: f64,
    pub sunset: f64,
    pub indoor: f64,
    pub outdoor: f64,
    pub neutral: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilitiesPayload {
    pub profile: String,
    pub manifest_sha256: String,
    pub execution_provider: String,
    pub onnxruntime_available: bool,
    pub available_roles: Vec<String>,
    pub research_models_enabled: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PortraitObservationsPayload {
    pub manifest_sha256: String,
    pub execution_provider: String,
    /// Role -> staged L8 mask (`person`, `hair`, `skin`, `teeth`, `glasses`).
    pub masks: BTreeMap<String, StagedFileArtifact>,
    /// Optional staged little-endian `f32` metric depth plane (meters).
    pub metric_depth_f32: Option<StagedFileArtifact>,
    pub faces: Vec<WireFaceObservation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StylesAndTextureObservationsPayload {
    pub manifest_sha256: String,
    pub execution_provider: String,
    /// Semantic L8 masks (`person`, `skin`, `sky`, `hair`, `faceskin`, `teeth`, `glasses`).
    pub masks: BTreeMap<String, StagedFileArtifact>,
    /// Per-person distinct instance L8 masks (`instance-1`, `instance-2`, ...).
    pub person_instances: BTreeMap<String, StagedFileArtifact>,
    pub faces: Vec<WireFaceObservation>,
    pub hands: Vec<WireHandObservation>,
    pub scene_logits: Option<WireSiglipLogits>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferResponse {
    pub schema_version: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CapabilitiesPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portrait: Option<PortraitObservationsPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub styles_and_texture: Option<StylesAndTextureObservationsPayload>,
}

impl InferResponse {
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            schema_version: INFER_PROTOCOL_SCHEMA_VERSION,
            ok: false,
            error: Some(message.into()),
            capabilities: None,
            portrait: None,
            styles_and_texture: None,
        }
    }
}
