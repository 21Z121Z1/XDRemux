//! Cross-platform persistent subprocess client for `xdremux-infer`
//! (Windows / Linux / macOS, zero platform-specific unsafe or Unix-only crates).
//!
//! Enforces strict boundary validation on every frame and every staged `.l8` /
//! `.f32` file returned by `xdremux-infer` (SHA-256 verification, byte length
//! check, finite float check, 8 MiB JSON limit, bounded timeout, and immediate
//! kill + reap on any failure or timeout).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use xdremux_engine::{
    AppleL8Mask, PortableModelProfile, SiglipSceneLogits, TextureFaceObservation,
    TextureFacePoseDegrees, TextureNormalizedPoint, TextureNormalizedRect,
};
use xdremux_format::Sha256;

use crate::{Result, RuntimeError};

const INFER_SCHEMA_VERSION: u32 = 1;
const PERSISTENT_ARG: &str = "--persistent-json-lines";
const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_INFER_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 64 * 1024;
const MAX_MASK_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PortableInferConfig {
    pub executable: PathBuf,
    pub models_dir: PathBuf,
    pub profile: PortableModelProfile,
    pub allow_research_models: bool,
    pub timeout: Duration,
}

impl PortableInferConfig {
    pub fn discover(
        models_dir_override: Option<&Path>,
        profile: PortableModelProfile,
        allow_research_models: bool,
    ) -> Result<Self> {
        let executable = discover_infer_executable()?;
        let models_dir = discover_models_dir(models_dir_override)?;
        Ok(Self {
            executable,
            models_dir,
            profile,
            allow_research_models,
            timeout: DEFAULT_INFER_TIMEOUT,
        })
    }
}

/// Locate the `xdremux-infer` binary via `XDREMUX_INFER`, next to the running
/// `xdremux` binary, or on `PATH`.
pub fn discover_infer_executable() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("XDREMUX_INFER") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Ok(path);
        }
        return Err(RuntimeError::new(
            "portable inference helper",
            format!("XDREMUX_INFER does not exist: {}", path.display()),
        ));
    }
    let binary_name = if cfg!(windows) {
        "xdremux-infer.exe"
    } else {
        "xdremux-infer"
    };
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let sibling = dir.join(binary_name);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&paths) {
            let candidate = entry.join(binary_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(RuntimeError::new(
        "portable inference helper",
        format!(
            "could not find '{binary_name}' next to xdremux or on PATH; build it with `cargo build -p xdremux-infer` or set XDREMUX_INFER"
        ),
    ))
}

/// Resolve the models directory containing `models.json` and ONNX weights.
pub fn discover_models_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Ok(env_dir) = std::env::var("XDREMUX_MODELS_DIR") {
        let path = PathBuf::from(env_dir);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let base = PathBuf::from(home);
        #[cfg(target_os = "macos")]
        let default_dir = base.join("Library/Caches/xdremux/models");
        #[cfg(target_os = "windows")]
        let default_dir = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| base.join("AppData/Local"))
            .join("xdremux/models");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let default_dir = std::env::var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| base.join(".cache"))
            .join("xdremux/models");
        return Ok(default_dir);
    }
    Err(RuntimeError::new(
        "portable inference models",
        "no models directory configured; pass --models-dir or set XDREMUX_MODELS_DIR",
    ))
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct InferCapabilities {
    pub profile: String,
    pub manifest_sha256: String,
    pub execution_provider: String,
    pub onnxruntime_available: bool,
    pub available_roles: Vec<String>,
    pub research_models_enabled: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PortableMetricDepth {
    pub width: u32,
    pub height: u32,
    pub meters: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct PortablePortraitObservations {
    pub manifest_sha256: String,
    pub execution_provider: String,
    pub masks: BTreeMap<String, AppleL8Mask>,
    pub metric_depth: Option<PortableMetricDepth>,
    pub faces: Vec<TextureFaceObservation>,
}

#[derive(Debug, Clone)]
pub struct PortableStylesObservations {
    pub manifest_sha256: String,
    pub execution_provider: String,
    pub masks: BTreeMap<String, AppleL8Mask>,
    pub person_instances: BTreeMap<String, AppleL8Mask>,
    pub faces: Vec<TextureFaceObservation>,
    pub hands: Vec<Vec<TextureNormalizedPoint>>,
    pub scene_logits: Option<SiglipSceneLogits>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
enum WireRequest<'a> {
    Capabilities {
        models_dir: &'a str,
        profile: &'a str,
        allow_research_models: bool,
    },
    InferPortrait {
        models_dir: &'a str,
        profile: &'a str,
        allow_research_models: bool,
        rgb8_path: &'a str,
        width: u32,
        height: u32,
        need_depth: bool,
        staging_dir: &'a str,
    },
    InferStylesAndTexture {
        models_dir: &'a str,
        profile: &'a str,
        allow_research_models: bool,
        rgb8_path: &'a str,
        width: u32,
        height: u32,
        staging_dir: &'a str,
    },
}

#[derive(Debug, Deserialize)]
struct WireStagedFile {
    path: String,
    width: u32,
    height: u32,
    sha256: String,
    byte_len: u64,
}

#[derive(Debug, Deserialize)]
struct WireFace {
    bbox_xywh: [f64; 4],
    confidence: f64,
    pose_deg: [f64; 3],
    landmarks_76: Vec<[f64; 2]>,
}

#[derive(Debug, Deserialize)]
struct WireHand {
    points_xy: Vec<[f64; 2]>,
}

#[derive(Debug, Deserialize)]
struct WireSiglipLogits {
    food: f64,
    sunset: f64,
    indoor: f64,
    outdoor: f64,
    neutral: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct WirePortraitPayload {
    manifest_sha256: String,
    execution_provider: String,
    masks: BTreeMap<String, WireStagedFile>,
    metric_depth_f32: Option<WireStagedFile>,
    faces: Vec<WireFace>,
}

#[derive(Debug, Deserialize)]
struct WireStylesPayload {
    manifest_sha256: String,
    execution_provider: String,
    masks: BTreeMap<String, WireStagedFile>,
    person_instances: BTreeMap<String, WireStagedFile>,
    faces: Vec<WireFace>,
    hands: Vec<WireHand>,
    scene_logits: Option<WireSiglipLogits>,
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    schema_version: u32,
    ok: bool,
    error: Option<String>,
    capabilities: Option<InferCapabilities>,
    portrait: Option<WirePortraitPayload>,
    styles_and_texture: Option<WireStylesPayload>,
}

enum StreamEvent {
    Line(Vec<u8>),
    Error(io::Error),
    Eof,
}

struct InferSession {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<StreamEvent>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<Vec<u8>>>,
}

impl InferSession {
    fn spawn(executable: &Path) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg(PERSISTENT_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                RuntimeError::new(
                    "portable inference helper",
                    format!("failed to spawn {}: {e}", executable.display()),
                )
            })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            RuntimeError::new("portable inference helper", "helper stdin pipe missing")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            RuntimeError::new("portable inference helper", "helper stdout pipe missing")
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            RuntimeError::new("portable inference helper", "helper stderr pipe missing")
        })?;

        let (tx, rx) = mpsc::channel();
        let stdout_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut buf = Vec::new();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => {
                        let _ = tx.send(StreamEvent::Eof);
                        break;
                    }
                    Ok(n) if n > MAX_FRAME_BYTES => {
                        let _ = tx.send(StreamEvent::Error(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "inference response frame exceeded 8 MiB limit",
                        )));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(StreamEvent::Line(buf)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(StreamEvent::Error(err));
                        break;
                    }
                }
            }
        });

        let stderr_thread = thread::spawn(move || {
            let mut out = Vec::new();
            let mut limited = stderr.take(MAX_DIAGNOSTIC_BYTES as u64);
            let _ = limited.read_to_end(&mut out);
            out
        });

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            rx,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
        })
    }

    fn kill_and_reap(&mut self) -> String {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            if let Ok(bytes) = handle.join() {
                return String::from_utf8_lossy(&bytes).trim().to_owned();
            }
        }
        String::new()
    }
}

impl Drop for InferSession {
    fn drop(&mut self) {
        let _ = self.kill_and_reap();
    }
}

pub struct PortableInferClient {
    config: PortableInferConfig,
    session: Mutex<Option<InferSession>>,
}

impl PortableInferClient {
    pub fn new(config: PortableInferConfig) -> Self {
        Self {
            config,
            session: Mutex::new(None),
        }
    }

    fn send_request(&self, request: &WireRequest<'_>, timeout: Duration) -> Result<WireResponse> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| RuntimeError::new("portable inference helper", "session lock poisoned"))?;
        if guard.is_none() {
            *guard = Some(InferSession::spawn(&self.config.executable)?);
        }
        let session = guard.as_mut().expect("session initialized");
        let serialized = serde_json::to_vec(request)
            .map_err(|e| RuntimeError::external("portable inference request", e))?;
        if serialized.len() > MAX_FRAME_BYTES {
            return Err(RuntimeError::new(
                "portable inference helper",
                "request exceeds 8 MiB frame limit",
            ));
        }

        let write_result = if let Some(stdin) = session.stdin.as_mut() {
            stdin
                .write_all(&serialized)
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush())
        } else {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "helper stdin closed",
            ))
        };
        if let Err(err) = write_result {
            let diag = session.kill_and_reap();
            *guard = None;
            return Err(RuntimeError::new(
                "portable inference helper",
                format_helper_error(&format!("failed writing request: {err}"), &diag),
            ));
        }

        let recv = session.rx.recv_timeout(timeout);
        match recv {
            Ok(StreamEvent::Line(line)) => {
                let response: WireResponse = match serde_json::from_slice(&line) {
                    Ok(resp) => resp,
                    Err(e) => {
                        let diag = session.kill_and_reap();
                        *guard = None;
                        return Err(RuntimeError::new(
                            "portable inference helper",
                            format_helper_error(&format!("malformed response JSON: {e}"), &diag),
                        ));
                    }
                };
                if response.schema_version != INFER_SCHEMA_VERSION {
                    let diag = session.kill_and_reap();
                    *guard = None;
                    return Err(RuntimeError::new(
                        "portable inference helper",
                        format_helper_error(
                            &format!(
                                "unexpected protocol schema_version {}; expected {INFER_SCHEMA_VERSION}",
                                response.schema_version
                            ),
                            &diag,
                        ),
                    ));
                }
                if !response.ok {
                    return Err(RuntimeError::new(
                        "portable inference helper",
                        response
                            .error
                            .unwrap_or_else(|| "helper returned error without message".to_owned()),
                    ));
                }
                Ok(response)
            }
            Ok(StreamEvent::Eof) => {
                let diag = session.kill_and_reap();
                *guard = None;
                Err(RuntimeError::new(
                    "portable inference helper",
                    format_helper_error("helper exited unexpectedly before responding", &diag),
                ))
            }
            Ok(StreamEvent::Error(err)) => {
                let diag = session.kill_and_reap();
                *guard = None;
                Err(RuntimeError::new(
                    "portable inference helper",
                    format_helper_error(&format!("helper I/O error: {err}"), &diag),
                ))
            }
            Err(_) => {
                let diag = session.kill_and_reap();
                *guard = None;
                Err(RuntimeError::new(
                    "portable inference helper",
                    format_helper_error(
                        &format!("inference timed out after {}s", timeout.as_secs()),
                        &diag,
                    ),
                ))
            }
        }
    }

    pub fn capabilities(&self) -> Result<InferCapabilities> {
        let dir = self.config.models_dir.to_string_lossy();
        let response = self.send_request(
            &WireRequest::Capabilities {
                models_dir: &dir,
                profile: self.config.profile.as_str(),
                allow_research_models: self.config.allow_research_models,
            },
            DEFAULT_HANDSHAKE_TIMEOUT.min(self.config.timeout),
        )?;
        response.capabilities.ok_or_else(|| {
            RuntimeError::new(
                "portable inference helper",
                "capabilities response missing payload",
            )
        })
    }

    pub fn infer_portrait(
        &self,
        rgb8_path: &Path,
        width: u32,
        height: u32,
        need_depth: bool,
        staging_dir: &Path,
    ) -> Result<PortablePortraitObservations> {
        let dir = self.config.models_dir.to_string_lossy();
        let rgb = rgb8_path.to_string_lossy();
        let stage = staging_dir.to_string_lossy();
        let response = self.send_request(
            &WireRequest::InferPortrait {
                models_dir: &dir,
                profile: self.config.profile.as_str(),
                allow_research_models: self.config.allow_research_models,
                rgb8_path: &rgb,
                width,
                height,
                need_depth,
                staging_dir: &stage,
            },
            self.config.timeout,
        )?;
        let payload = response.portrait.ok_or_else(|| {
            RuntimeError::new(
                "portable inference helper",
                "infer-portrait response missing payload",
            )
        })?;
        let mut masks = BTreeMap::new();
        for (role, file) in &payload.masks {
            masks.insert(role.clone(), read_verified_l8_mask(file, staging_dir)?);
        }
        let metric_depth = match &payload.metric_depth_f32 {
            Some(file) => Some(read_verified_depth_f32(file, staging_dir)?),
            None => None,
        };
        if need_depth && metric_depth.is_none() {
            return Err(RuntimeError::new(
                "portable inference helper",
                "infer-portrait returned no metric depth plane when need_depth=true",
            ));
        }
        let faces = payload
            .faces
            .iter()
            .map(convert_wire_face)
            .collect::<Result<Vec<_>>>()?;
        Ok(PortablePortraitObservations {
            manifest_sha256: payload.manifest_sha256,
            execution_provider: payload.execution_provider,
            masks,
            metric_depth,
            faces,
        })
    }

    pub fn infer_styles_and_texture(
        &self,
        rgb8_path: &Path,
        width: u32,
        height: u32,
        staging_dir: &Path,
    ) -> Result<PortableStylesObservations> {
        let dir = self.config.models_dir.to_string_lossy();
        let rgb = rgb8_path.to_string_lossy();
        let stage = staging_dir.to_string_lossy();
        let response = self.send_request(
            &WireRequest::InferStylesAndTexture {
                models_dir: &dir,
                profile: self.config.profile.as_str(),
                allow_research_models: self.config.allow_research_models,
                rgb8_path: &rgb,
                width,
                height,
                staging_dir: &stage,
            },
            self.config.timeout,
        )?;
        let payload = response.styles_and_texture.ok_or_else(|| {
            RuntimeError::new(
                "portable inference helper",
                "infer-styles-and-texture response missing payload",
            )
        })?;
        let mut masks = BTreeMap::new();
        for (role, file) in &payload.masks {
            masks.insert(role.clone(), read_verified_l8_mask(file, staging_dir)?);
        }
        let mut person_instances = BTreeMap::new();
        for (role, file) in &payload.person_instances {
            person_instances.insert(role.clone(), read_verified_l8_mask(file, staging_dir)?);
        }
        let faces = payload
            .faces
            .iter()
            .map(convert_wire_face)
            .collect::<Result<Vec<_>>>()?;
        let mut hands = Vec::with_capacity(payload.hands.len());
        for hand in &payload.hands {
            let mut pts = Vec::with_capacity(hand.points_xy.len());
            for &[x, y] in &hand.points_xy {
                if !x.is_finite() || !y.is_finite() {
                    return Err(RuntimeError::new(
                        "portable inference helper",
                        "hand landmark contains non-finite coordinate",
                    ));
                }
                pts.push(TextureNormalizedPoint::new(
                    x.clamp(0.0, 1.0),
                    y.clamp(0.0, 1.0),
                ));
            }
            hands.push(pts);
        }
        let scene_logits = payload.scene_logits.map(|s| SiglipSceneLogits {
            food: s.food,
            sunset: s.sunset,
            indoor: s.indoor,
            outdoor: s.outdoor,
            neutral: s.neutral,
        });
        Ok(PortableStylesObservations {
            manifest_sha256: payload.manifest_sha256,
            execution_provider: payload.execution_provider,
            masks,
            person_instances,
            faces,
            hands,
            scene_logits,
        })
    }
}

fn format_helper_error(message: &str, stderr: &str) -> String {
    if stderr.is_empty() {
        message.to_owned()
    } else {
        format!("{message}; helper stderr: {stderr}")
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn read_verified_staged_bytes(file: &WireStagedFile, expected_dir: &Path) -> Result<Vec<u8>> {
    let path = Path::new(&file.path);
    let canonical_dir = fs::canonicalize(expected_dir)
        .map_err(|e| RuntimeError::external("portable inference staging dir", e))?;
    let canonical_file = fs::canonicalize(path)
        .map_err(|e| RuntimeError::external("portable inference staged artifact", e))?;
    if !canonical_file.starts_with(&canonical_dir) {
        return Err(RuntimeError::new(
            "portable inference helper",
            "staged artifact path escapes staging directory",
        ));
    }
    if file.byte_len as usize > MAX_MASK_BYTES {
        return Err(RuntimeError::new(
            "portable inference helper",
            "staged artifact exceeds maximum buffer limit",
        ));
    }
    let bytes = fs::read(&canonical_file)
        .map_err(|e| RuntimeError::external("portable inference staged artifact", e))?;
    if bytes.len() as u64 != file.byte_len {
        return Err(RuntimeError::new(
            "portable inference helper",
            format!(
                "staged artifact byte length mismatch: expected {}, got {}",
                file.byte_len,
                bytes.len()
            ),
        ));
    }
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != file.sha256 {
        return Err(RuntimeError::new(
            "portable inference helper",
            format!(
                "staged artifact SHA-256 mismatch: expected {}, got {actual_sha}",
                file.sha256
            ),
        ));
    }
    Ok(bytes)
}

fn read_verified_l8_mask(file: &WireStagedFile, expected_dir: &Path) -> Result<AppleL8Mask> {
    let bytes = read_verified_staged_bytes(file, expected_dir)?;
    AppleL8Mask::new(file.width, file.height, bytes)
        .map_err(|e| RuntimeError::external("portable inference L8 mask", e))
}

fn read_verified_depth_f32(
    file: &WireStagedFile,
    expected_dir: &Path,
) -> Result<PortableMetricDepth> {
    let bytes = read_verified_staged_bytes(file, expected_dir)?;
    let expected = usize::try_from(file.width)
        .ok()
        .and_then(|w| {
            usize::try_from(file.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| RuntimeError::new("portable inference depth", "depth geometry overflows"))?;
    if bytes.len() != expected {
        return Err(RuntimeError::new(
            "portable inference depth",
            format!(
                "metric depth plane has {} bytes; expected {expected}",
                bytes.len()
            ),
        ));
    }
    let mut meters = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.as_chunks::<4>().0 {
        let z = f32::from_le_bytes(*chunk);
        if !z.is_finite() || z <= 0.0 {
            return Err(RuntimeError::new(
                "portable inference depth",
                "metric depth plane contains non-finite or non-positive depth value",
            ));
        }
        meters.push(z);
    }
    Ok(PortableMetricDepth {
        width: file.width,
        height: file.height,
        meters,
    })
}

fn convert_wire_face(face: &WireFace) -> Result<TextureFaceObservation> {
    if face.landmarks_76.len() != 76 {
        return Err(RuntimeError::new(
            "portable inference face",
            format!(
                "expected 76 face landmarks; received {}",
                face.landmarks_76.len()
            ),
        ));
    }
    let roi = TextureNormalizedRect {
        x: face.bbox_xywh[0],
        y: face.bbox_xywh[1],
        width: face.bbox_xywh[2],
        height: face.bbox_xywh[3],
    };
    if !roi.is_valid() {
        return Err(RuntimeError::new(
            "portable inference face",
            "detected face ROI is invalid",
        ));
    }
    if !face.confidence.is_finite() || !(0.0..=1.0).contains(&face.confidence) {
        return Err(RuntimeError::new(
            "portable inference face",
            "detected face confidence is non-finite or outside [0, 1]",
        ));
    }
    let pose = TextureFacePoseDegrees {
        pitch: face.pose_deg[0],
        yaw: face.pose_deg[1],
        roll: face.pose_deg[2],
    };
    if !pose.is_valid() {
        return Err(RuntimeError::new(
            "portable inference face",
            "detected face pose is non-finite or out of range",
        ));
    }
    let mut lm = [TextureNormalizedPoint::new(0.0, 0.0); 76];
    for (slot, &[x, y]) in lm.iter_mut().zip(face.landmarks_76.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return Err(RuntimeError::new(
                "portable inference face",
                "face landmark contains non-finite coordinate",
            ));
        }
        *slot = TextureNormalizedPoint::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
    }
    Ok(TextureFaceObservation {
        face_roi: roi.clamped_unit(),
        confidence: face.confidence,
        pose,
        landmarks_76: lm,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_fake_helper(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn infer_client_verifies_sha256_and_rejects_tampered_or_nan_or_timed_out_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let rgb = dir.path().join("in.rgb");
        fs::write(&rgb, vec![128_u8; 4 * 4 * 3]).unwrap();

        // 1. Tampered SHA-256 must fail closed.
        let bad_sha = write_fake_helper(
            dir.path(),
            "bad-sha.py",
            r#"#!/usr/bin/env python3
import json, pathlib, sys
for line in sys.stdin:
    req = json.loads(line)
    p = pathlib.Path(req["staging_dir"]) / "person.l8"
    p.write_bytes(bytes([255]*16))
    print(json.dumps({
        "schema_version": 1, "ok": True,
        "portrait": {
            "manifest_sha256": "0"*64, "execution_provider": "CPU",
            "masks": {"person": {"path": str(p), "width": 4, "height": 4, "sha256": "f"*64, "byte_len": 16}},
            "metric_depth_f32": None, "faces": []
        }
    }), flush=True)
"#,
        );
        let client = PortableInferClient::new(PortableInferConfig {
            executable: bad_sha,
            models_dir: dir.path().to_path_buf(),
            profile: PortableModelProfile::Standard,
            allow_research_models: false,
            timeout: Duration::from_secs(5),
        });
        let err = client
            .infer_portrait(&rgb, 4, 4, false, &stage)
            .unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"), "{err}");

        // 2. NaN depth must fail closed.
        let nan_depth = write_fake_helper(
            dir.path(),
            "nan-depth.py",
            r#"#!/usr/bin/env python3
import hashlib, json, pathlib, struct, sys
for line in sys.stdin:
    req = json.loads(line)
    p = pathlib.Path(req["staging_dir"]) / "depth.f32"
    raw = struct.pack("<4f", 1.0, float("nan"), 2.0, 3.0)
    p.write_bytes(raw)
    print(json.dumps({
        "schema_version": 1, "ok": True,
        "portrait": {
            "manifest_sha256": "0"*64, "execution_provider": "CPU",
            "masks": {},
            "metric_depth_f32": {"path": str(p), "width": 2, "height": 2, "sha256": hashlib.sha256(raw).hexdigest(), "byte_len": len(raw)},
            "faces": []
        }
    }), flush=True)
"#,
        );
        let client2 = PortableInferClient::new(PortableInferConfig {
            executable: nan_depth,
            models_dir: dir.path().to_path_buf(),
            profile: PortableModelProfile::Standard,
            allow_research_models: false,
            timeout: Duration::from_secs(5),
        });
        let err2 = client2
            .infer_portrait(&rgb, 4, 4, true, &stage)
            .unwrap_err();
        assert!(err2.to_string().contains("non-finite"), "{err2}");

        // 3. Hung helper must time out and be killed cleanly.
        let hung = write_fake_helper(
            dir.path(),
            "hung.py",
            "#!/usr/bin/env python3\nimport sys, time\nfor _ in sys.stdin:\n    time.sleep(30)\n",
        );
        let client3 = PortableInferClient::new(PortableInferConfig {
            executable: hung,
            models_dir: dir.path().to_path_buf(),
            profile: PortableModelProfile::Standard,
            allow_research_models: false,
            timeout: Duration::from_millis(200),
        });
        let err3 = client3.capabilities().unwrap_err();
        assert!(err3.to_string().contains("timed out"), "{err3}");
    }

    fn styles_face_helper(dir: &Path, name: &str, confidence: &str) -> PortableInferClient {
        let body = format!(
            r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    json.loads(line)
    face = {{"bbox_xywh": [0.2, 0.3, 0.25, 0.3], "confidence": {confidence},
             "pose_deg": [2.0, -4.0, 1.0], "landmarks_76": [[0.3, 0.4]] * 76}}
    print(json.dumps({{
        "schema_version": 1, "ok": True,
        "styles_and_texture": {{
            "manifest_sha256": "0"*64, "execution_provider": "CPU",
            "masks": {{}}, "person_instances": {{}}, "faces": [face],
            "hands": [], "scene_logits": None
        }}
    }}), flush=True)
"#
        );
        let executable = write_fake_helper(dir, name, &body);
        PortableInferClient::new(PortableInferConfig {
            executable,
            models_dir: dir.to_path_buf(),
            profile: PortableModelProfile::Standard,
            allow_research_models: false,
            timeout: Duration::from_secs(5),
        })
    }

    #[test]
    fn styles_face_observation_keeps_detector_confidence_and_rejects_out_of_range() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let rgb = dir.path().join("in.rgb");
        fs::write(&rgb, vec![128_u8; 4 * 4 * 3]).unwrap();

        let observed = styles_face_helper(dir.path(), "face-037.py", "0.37")
            .infer_styles_and_texture(&rgb, 4, 4, &stage)
            .unwrap();
        assert_eq!(observed.faces.len(), 1);
        assert_eq!(observed.faces[0].confidence, 0.37);

        for (name, value) in [("face-over.py", "1.5"), ("face-negative.py", "-0.1")] {
            let err = styles_face_helper(dir.path(), name, value)
                .infer_styles_and_texture(&rgb, 4, 4, &stage)
                .unwrap_err();
            assert!(err.to_string().contains("confidence"), "{err}");
        }
    }
}
