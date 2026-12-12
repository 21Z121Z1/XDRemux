//! Manifest-driven ONNX model registry with mandatory SHA-256 verification and
//! explicit research-only license gating (e.g. user-supplied BYO Depth Pro 2).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILE_NAME: &str = "models.json";

/// Precomputed normalized SigLIP text prototype embeddings for the 5 fixed
/// scene prompts (`food`, `sunset`, `indoor`, `outdoor`, `neutral`), removing
/// any runtime tokenizer or text-tower dependency.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SiglipTextPrototypes {
    pub food: Vec<f32>,
    pub sunset: Vec<f32>,
    pub indoor: Vec<f32>,
    pub outdoor: Vec<f32>,
    pub neutral: Vec<f32>,
    #[serde(default = "default_logit_scale")]
    pub logit_scale: f32,
    #[serde(default)]
    pub logit_bias: f32,
}

fn default_logit_scale() -> f32 {
    1.0
}

impl SiglipTextPrototypes {
    pub fn validate(&self) -> Result<usize, String> {
        let dim = self.food.len();
        if dim == 0 {
            return Err("SigLIP text prototype vectors must be non-empty".to_owned());
        }
        for (name, vec) in [
            ("food", &self.food),
            ("sunset", &self.sunset),
            ("indoor", &self.indoor),
            ("outdoor", &self.outdoor),
            ("neutral", &self.neutral),
        ] {
            if vec.len() != dim {
                return Err(format!(
                    "SigLIP prototype '{name}' has dimension {}; expected {dim}",
                    vec.len()
                ));
            }
            if vec.iter().any(|v| !v.is_finite()) {
                return Err(format!(
                    "SigLIP prototype '{name}' contains non-finite value"
                ));
            }
        }
        if !self.logit_scale.is_finite() || !self.logit_bias.is_finite() {
            return Err("SigLIP logit_scale and logit_bias must be finite".to_owned());
        }
        Ok(dim)
    }
}

/// One model weight declaration inside a profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelRoleSpec {
    /// Adapter implementation identifier (e.g. `depth_anything_v2_metric`,
    /// `depth_anything_3_metric`, `depth_pro_2`, `modnet`, `birefnet`,
    /// `rtdetr`, `rfdetr_seg`, `u2net_sky`, `yunet`, `mediapipe_face_landmarker`,
    /// `6drepnet`, `mediapipe_selfie_multiclass`, `mediapipe_hand_landmarker`,
    /// `sam_prompt`, `siglip_vision`).
    pub kind: String,
    /// Relative path to the primary `.onnx` file under `models_dir`.
    pub path: String,
    /// Required lowercase 64-char SHA-256 hex digest of `path`.
    pub sha256: String,
    /// Declared upstream SPDX / license identifier (e.g. `Apache-2.0`, `MIT`,
    /// `GPL-3.0-only`, or `Research-Only`).
    pub license: String,
    /// When `true` (or when `kind == "depth_pro_2"`), requires explicit
    /// `--allow-research-models` opt-in at runtime.
    #[serde(default)]
    pub research_only: bool,
    /// Optional secondary decoder `.onnx` path (for two-stage SAM encoder+decoder).
    #[serde(default)]
    pub decoder_path: Option<String>,
    /// Required SHA-256 when `decoder_path` is set.
    #[serde(default)]
    pub decoder_sha256: Option<String>,
    #[serde(default)]
    pub input_width: Option<u32>,
    #[serde(default)]
    pub input_height: Option<u32>,
    #[serde(default)]
    pub mean: Option<[f32; 3]>,
    #[serde(default)]
    pub std: Option<[f32; 3]>,
    #[serde(default)]
    pub nhwc: bool,
    #[serde(default)]
    pub siglip_prototypes: Option<SiglipTextPrototypes>,
}

impl ModelRoleSpec {
    pub fn is_research_only(&self) -> bool {
        self.research_only
            || self.kind.eq_ignore_ascii_case("depth_pro_2")
            || self.license.to_ascii_lowercase().contains("research")
            || self.license.to_ascii_lowercase().contains("non-commercial")
            || self.license.to_ascii_lowercase().contains("nc")
    }
}

/// Complete role map for one quality profile (`standard` or `high-quality`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelProfileSpec {
    #[serde(default)]
    pub depth: Option<ModelRoleSpec>,
    #[serde(default)]
    pub person: Option<ModelRoleSpec>,
    #[serde(default)]
    pub person_instances: Option<ModelRoleSpec>,
    #[serde(default)]
    pub sky: Option<ModelRoleSpec>,
    #[serde(default)]
    pub face_detect: Option<ModelRoleSpec>,
    #[serde(default)]
    pub face_landmarks: Option<ModelRoleSpec>,
    #[serde(default)]
    pub face_pose: Option<ModelRoleSpec>,
    #[serde(default)]
    pub selfie_multiclass: Option<ModelRoleSpec>,
    #[serde(default)]
    pub hands: Option<ModelRoleSpec>,
    /// Optional Apache-2.0 SAM / MobileSAM / SAM 2.1 promptable refiner for
    /// `glasses` and `teeth`.
    #[serde(default)]
    pub sam_prompt: Option<ModelRoleSpec>,
    #[serde(default)]
    pub scene_vision: Option<ModelRoleSpec>,
}

impl ModelProfileSpec {
    pub fn named_roles(&self) -> Vec<(&'static str, &ModelRoleSpec)> {
        let mut out = Vec::new();
        for (name, slot) in [
            ("depth", &self.depth),
            ("person", &self.person),
            ("person_instances", &self.person_instances),
            ("sky", &self.sky),
            ("face_detect", &self.face_detect),
            ("face_landmarks", &self.face_landmarks),
            ("face_pose", &self.face_pose),
            ("selfie_multiclass", &self.selfie_multiclass),
            ("hands", &self.hands),
            ("sam_prompt", &self.sam_prompt),
            ("scene_vision", &self.scene_vision),
        ] {
            if let Some(spec) = slot {
                out.push((name, spec));
            }
        }
        out
    }
}

/// Top-level `models.json` manifest structure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelsManifest {
    pub schema_version: u32,
    pub profiles: BTreeMap<String, ModelProfileSpec>,
}

/// One verified on-disk model role ready for ONNX Runtime session creation.
#[derive(Debug, Clone)]
pub struct VerifiedModelFile {
    pub role: String,
    pub spec: ModelRoleSpec,
    pub absolute_path: PathBuf,
    pub absolute_decoder_path: Option<PathBuf>,
}

/// Verified profile manifest bound to its exact SHA-256 and verified weight files.
#[derive(Debug, Clone)]
pub struct VerifiedProfile {
    pub profile_name: String,
    pub manifest_sha256: String,
    pub files: BTreeMap<String, VerifiedModelFile>,
    pub research_models_enabled: Vec<String>,
}

/// Summary record returned by `verify-models` and `capabilities`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoleVerificationSummary {
    pub role: String,
    pub kind: String,
    pub path: String,
    pub license: String,
    pub research_only: bool,
    pub sha256: String,
    pub verified: bool,
    pub error: Option<String>,
}

pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("cannot open model file {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("cannot read model file {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn resolve_safe_relative(base: &Path, relative: &str) -> Result<PathBuf, String> {
    if relative.is_empty() {
        return Err("model path must be non-empty".to_owned());
    }
    let rel = Path::new(relative);
    if rel.is_absolute() {
        return Err(format!(
            "model path '{relative}' must be relative to models_dir"
        ));
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "model path '{relative}' escapes models_dir via parent/root component"
                ));
            }
        }
    }
    Ok(base.join(rel))
}

/// Load `models.json` from `models_dir` and verify every weight file for
/// `profile_name` against its pinned SHA-256 and license policy.
pub fn load_and_verify_profile(
    models_dir: &Path,
    profile_name: &str,
    allow_research_models: bool,
) -> Result<VerifiedProfile, String> {
    let manifest_path = models_dir.join(MANIFEST_FILE_NAME);
    let raw = fs::read(&manifest_path).map_err(|e| {
        format!(
            "cannot read model manifest {}: {e} (configure --models-dir or XDREMUX_MODELS_DIR)",
            manifest_path.display()
        )
    })?;
    let manifest_sha256 = sha256_bytes_hex(&raw);
    let manifest: ModelsManifest = serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid {}: {e}", manifest_path.display()))?;
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported models.json schema_version {}; expected {MANIFEST_SCHEMA_VERSION}",
            manifest.schema_version
        ));
    }
    let profile = manifest.profiles.get(profile_name).ok_or_else(|| {
        let available: Vec<&str> = manifest.profiles.keys().map(String::as_str).collect();
        format!(
            "profile '{profile_name}' not found in {} (available: {:?})",
            manifest_path.display(),
            available
        )
    })?;

    let mut files = BTreeMap::new();
    let mut research_models_enabled = Vec::new();
    for (role, spec) in profile.named_roles() {
        if spec.is_research_only() {
            if !allow_research_models {
                return Err(format!(
                    "model role '{role}' (kind='{}', license='{}') is marked research-only (e.g. user-supplied Depth Pro 2); pass --allow-research-models to explicitly acknowledge research-only license terms, or switch to an Apache-2.0 depth model",
                    spec.kind, spec.license
                ));
            }
            research_models_enabled.push(format!("{role}:{} ({})", spec.kind, spec.license));
        }
        if !is_valid_sha256_hex(&spec.sha256) {
            return Err(format!(
                "role '{role}' has malformed sha256 '{}' (expected 64 lowercase hex chars)",
                spec.sha256
            ));
        }
        let absolute_path = resolve_safe_relative(models_dir, &spec.path)?;
        let actual_sha = sha256_file_hex(&absolute_path)?;
        if actual_sha != spec.sha256 {
            return Err(format!(
                "SHA-256 mismatch for role '{role}' ({}): expected {}, got {actual_sha}",
                absolute_path.display(),
                spec.sha256
            ));
        }
        let absolute_decoder_path = match (&spec.decoder_path, &spec.decoder_sha256) {
            (Some(dec_rel), Some(dec_sha)) => {
                if !is_valid_sha256_hex(dec_sha) {
                    return Err(format!(
                        "role '{role}' has malformed decoder_sha256 '{dec_sha}'"
                    ));
                }
                let dec_abs = resolve_safe_relative(models_dir, dec_rel)?;
                let actual_dec = sha256_file_hex(&dec_abs)?;
                if actual_dec != *dec_sha {
                    return Err(format!(
                        "SHA-256 mismatch for role '{role}' decoder ({}): expected {dec_sha}, got {actual_dec}",
                        dec_abs.display()
                    ));
                }
                Some(dec_abs)
            }
            (Some(_), None) => {
                return Err(format!(
                    "role '{role}' specifies decoder_path without decoder_sha256"
                ));
            }
            (None, Some(_)) => {
                return Err(format!(
                    "role '{role}' specifies decoder_sha256 without decoder_path"
                ));
            }
            (None, None) => None,
        };
        if let Some(prototypes) = &spec.siglip_prototypes {
            prototypes.validate()?;
        }
        files.insert(
            role.to_owned(),
            VerifiedModelFile {
                role: role.to_owned(),
                spec: spec.clone(),
                absolute_path,
                absolute_decoder_path,
            },
        );
    }

    Ok(VerifiedProfile {
        profile_name: profile_name.to_owned(),
        manifest_sha256,
        files,
        research_models_enabled,
    })
}

/// Inspect and verify every role in a profile, returning detailed per-role
/// status for `xdremux models verify` / `xdremux-infer verify-models`.
pub fn audit_profile(
    models_dir: &Path,
    profile_name: &str,
    allow_research_models: bool,
) -> Result<(String, Vec<RoleVerificationSummary>), String> {
    let manifest_path = models_dir.join(MANIFEST_FILE_NAME);
    let raw = fs::read(&manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let manifest_sha = sha256_bytes_hex(&raw);
    let manifest: ModelsManifest = serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid {}: {e}", manifest_path.display()))?;
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported models.json schema_version {}; expected {MANIFEST_SCHEMA_VERSION}",
            manifest.schema_version
        ));
    }
    let profile = manifest
        .profiles
        .get(profile_name)
        .ok_or_else(|| format!("profile '{profile_name}' not found in models.json"))?;

    let mut summaries = Vec::new();
    for (role, spec) in profile.named_roles() {
        let research = spec.is_research_only();
        let err = if research && !allow_research_models {
            Some("research-only model requires --allow-research-models".to_owned())
        } else if !is_valid_sha256_hex(&spec.sha256) {
            Some("malformed sha256".to_owned())
        } else {
            match resolve_safe_relative(models_dir, &spec.path).and_then(|p| sha256_file_hex(&p)) {
                Ok(actual) if actual == spec.sha256 => {
                    match (&spec.decoder_path, &spec.decoder_sha256) {
                        (Some(dp), Some(ds)) => resolve_safe_relative(models_dir, dp)
                            .and_then(|p| sha256_file_hex(&p))
                            .err()
                            .or_else(|| {
                                let actual = resolve_safe_relative(models_dir, dp)
                                    .and_then(|p| sha256_file_hex(&p))
                                    .ok()?;
                                (actual != *ds).then(|| "decoder SHA-256 mismatch".to_owned())
                            }),
                        (Some(_), None) => Some("missing decoder_sha256".to_owned()),
                        (None, Some(_)) => Some("missing decoder_path".to_owned()),
                        (None, None) => None,
                    }
                }
                Ok(actual) => Some(format!("SHA-256 mismatch (actual {actual})")),
                Err(e) => Some(e),
            }
        };
        summaries.push(RoleVerificationSummary {
            role: role.to_owned(),
            kind: spec.kind.clone(),
            path: spec.path.clone(),
            license: spec.license.clone(),
            research_only: research,
            sha256: spec.sha256.clone(),
            verified: err.is_none(),
            error: err,
        });
    }
    Ok((manifest_sha, summaries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_verifies_sha256_rejects_tampering_and_gates_research_only_depth_pro_2() {
        let dir = tempfile::tempdir().unwrap();
        let weight_bytes = b"synthetic-onnx-payload";
        let weight_sha = sha256_bytes_hex(weight_bytes);
        fs::write(dir.path().join("depth.onnx"), weight_bytes).unwrap();

        let manifest = ModelsManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            profiles: BTreeMap::from([
                (
                    "standard".to_owned(),
                    ModelProfileSpec {
                        depth: Some(ModelRoleSpec {
                            kind: "depth_anything_v2_metric".to_owned(),
                            path: "depth.onnx".to_owned(),
                            sha256: weight_sha.clone(),
                            license: "Apache-2.0".to_owned(),
                            research_only: false,
                            decoder_path: None,
                            decoder_sha256: None,
                            input_width: Some(518),
                            input_height: Some(518),
                            mean: None,
                            std: None,
                            nhwc: false,
                            siglip_prototypes: None,
                        }),
                        ..ModelProfileSpec::default()
                    },
                ),
                (
                    "research".to_owned(),
                    ModelProfileSpec {
                        depth: Some(ModelRoleSpec {
                            kind: "depth_pro_2".to_owned(),
                            path: "depth.onnx".to_owned(),
                            sha256: weight_sha,
                            license: "Apple-AMLR-Research-Only".to_owned(),
                            research_only: true,
                            decoder_path: None,
                            decoder_sha256: None,
                            input_width: None,
                            input_height: None,
                            mean: None,
                            std: None,
                            nhwc: false,
                            siglip_prototypes: None,
                        }),
                        ..ModelProfileSpec::default()
                    },
                ),
            ]),
        };
        fs::write(
            dir.path().join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let verified = load_and_verify_profile(dir.path(), "standard", false).unwrap();
        assert_eq!(verified.files.len(), 1);
        assert!(verified.research_models_enabled.is_empty());

        // Research-only BYO Depth Pro 2 is refused unless explicitly acknowledged.
        let err = load_and_verify_profile(dir.path(), "research", false).unwrap_err();
        assert!(err.contains("--allow-research-models"), "{err}");
        let allowed = load_and_verify_profile(dir.path(), "research", true).unwrap();
        assert_eq!(allowed.research_models_enabled.len(), 1);

        // Tampering with the ONNX weight file fails closed.
        fs::write(dir.path().join("depth.onnx"), b"tampered-weights").unwrap();
        let tamper_err = load_and_verify_profile(dir.path(), "standard", false).unwrap_err();
        assert!(tamper_err.contains("SHA-256 mismatch"), "{tamper_err}");
    }
}
