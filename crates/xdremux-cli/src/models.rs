//! `xdremux models <list|verify>` subcommand for inspecting and verifying local
//! portable ONNX model manifests (`models.json`) and `xdremux-infer` runtime
//! readiness across Windows, Linux, and macOS.

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Subcommand};
use serde_json::{json, Value};
use xdremux_engine::PortableModelProfile;
use xdremux_runtime::{discover_models_dir, PortableInferClient, PortableInferConfig};

use crate::i18n::{message, Language};
use crate::CliOutcome;

#[derive(Debug, Args)]
pub(crate) struct ModelsArgs {
    #[command(subcommand)]
    command: ModelsSubcommand,
}

#[derive(Debug, Subcommand)]
enum ModelsSubcommand {
    /// List model roles, licenses, and file presence in the local models directory.
    List(ModelsQueryArgs),
    /// Verify models.json, SHA-256 checksums, research-only gates, and ONNX Runtime availability.
    Verify(ModelsQueryArgs),
}

#[derive(Debug, Args)]
struct ModelsQueryArgs {
    /// Directory containing models.json and ONNX weights (overrides XDREMUX_MODELS_DIR).
    #[arg(long, value_name = "DIR")]
    models_dir: Option<PathBuf>,
    /// Portable model profile: standard or high-quality.
    #[arg(long, default_value = "standard", value_name = "standard|high-quality", value_parser = parse_profile)]
    model_profile: PortableModelProfile,
    /// Explicitly allow user-supplied research-only weights (such as Depth Pro 2).
    #[arg(long)]
    allow_research_models: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    json: bool,
}

pub(crate) fn parse_profile(raw: &str) -> Result<PortableModelProfile, String> {
    raw.parse::<PortableModelProfile>()
        .map_err(|msg| format!("{msg} (got '{raw}')"))
}

pub(crate) fn run(
    language: Language,
    args: ModelsArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    match args.command {
        ModelsSubcommand::List(query) => run_list(language, query, stdout, stderr),
        ModelsSubcommand::Verify(query) => run_verify(language, query, stdout, stderr),
    }
}

fn run_list(
    language: Language,
    query: ModelsQueryArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let dir = match discover_models_dir(query.models_dir.as_deref()) {
        Ok(dir) => dir,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };
    let manifest_path = dir.join("models.json");
    let raw = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: could not read {}: {error} (prepare models.json with scripts/distribution/prepare_models.py)",
                    "错误：无法读取 {}：{error}（可使用 scripts/distribution/prepare_models.py 生成 models.json）",
                    manifest_path.display()
                )
            );
            return CliOutcome::Failure;
        }
    };
    let doc: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: invalid models.json: {error}",
                    "错误：无效的 models.json：{error}"
                )
            );
            return CliOutcome::Failure;
        }
    };

    let mut rows = Vec::new();
    if let Some(entries) = doc
        .get("profiles")
        .and_then(|p| p.get(query.model_profile.as_str()))
        .and_then(Value::as_object)
    {
        for (role, entry) in entries {
            let kind = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let file = entry.get("path").and_then(Value::as_str).unwrap_or("");
            let decoder_file = entry.get("decoder_path").and_then(Value::as_str);
            let license = entry
                .get("license")
                .and_then(Value::as_str)
                .unwrap_or("unspecified");
            let research_only = entry
                .get("research_only")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || kind == "depth_pro_2";
            let primary_present = !file.is_empty() && dir.join(file).is_file();
            let decoder_present =
                decoder_file.is_none_or(|p| !p.is_empty() && dir.join(p).is_file());
            let present = primary_present && decoder_present;
            rows.push(json!({
                "role": role,
                "kind": kind,
                "path": file,
                "decoder_path": decoder_file,
                "license": license,
                "research_only": research_only,
                "allowed": !research_only || query.allow_research_models,
                "present": present,
            }));
        }
    }

    if query.json {
        let out = json!({
            "command": "models-list",
            "models_dir": dir.to_string_lossy(),
            "profile": query.model_profile.as_str(),
            "allow_research_models": query.allow_research_models,
            "models": rows,
        });
        if serde_json::to_writer_pretty(&mut *stdout, &out)
            .and_then(|()| writeln!(stdout).map_err(serde_json::Error::io))
            .is_err()
        {
            return CliOutcome::Failure;
        }
        return CliOutcome::Success;
    }

    let _ = writeln!(
        stdout,
        "{}",
        message!(
            language,
            "models-dir: {} (profile={})",
            "模型目录：{}（配置={}）",
            dir.display(),
            query.model_profile.as_str()
        )
    );
    for row in &rows {
        let role = row["role"].as_str().unwrap_or("");
        let kind = row["kind"].as_str().unwrap_or("");
        let license = row["license"].as_str().unwrap_or("");
        let present = row["present"].as_bool().unwrap_or(false);
        let research = row["research_only"].as_bool().unwrap_or(false);
        let notice = if research { " [RESEARCH-ONLY]" } else { "" };
        let _ = writeln!(
            stdout,
            "  - {role}: kind={kind} license={license} present={present}{notice}"
        );
    }
    CliOutcome::Success
}

fn run_verify(
    language: Language,
    query: ModelsQueryArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let config = match PortableInferConfig::discover(
        query.models_dir.as_deref(),
        query.model_profile,
        query.allow_research_models,
    ) {
        Ok(cfg) => cfg,
        Err(error) => {
            if query.json {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "command": "models-verify",
                        "valid": false,
                        "error": error.to_string(),
                    })
                );
            } else {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
            }
            return CliOutcome::Failure;
        }
    };
    let client = PortableInferClient::new(config.clone());
    match client.capabilities() {
        Ok(caps) => {
            if !caps.research_models_enabled.is_empty() {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "warning: research-only models enabled ({}): for non-commercial research use only",
                        "警告：已启用仅供研究使用的模型（{}）：请确保仅用于非商业研究用途",
                        caps.research_models_enabled.join(", ")
                    )
                );
            }
            let valid = caps.onnxruntime_available;
            let ort_error = format!(
                "ONNX Runtime dynamic library is unavailable (execution_provider={}); set ORT_DYLIB_PATH or install libonnxruntime next to xdremux-infer",
                caps.execution_provider
            );
            if query.json {
                let mut out = json!({
                    "command": "models-verify",
                    "valid": valid,
                    "models_dir": config.models_dir.to_string_lossy(),
                    "profile": caps.profile,
                    "manifest_sha256": caps.manifest_sha256,
                    "execution_provider": caps.execution_provider,
                    "onnxruntime_available": caps.onnxruntime_available,
                    "available_roles": caps.available_roles,
                    "research_models_enabled": caps.research_models_enabled,
                });
                if !valid {
                    out["error"] = Value::String(ort_error.clone());
                }
                if serde_json::to_writer_pretty(&mut *stdout, &out)
                    .and_then(|()| writeln!(stdout).map_err(serde_json::Error::io))
                    .is_err()
                {
                    return CliOutcome::Failure;
                }
            } else if valid {
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "valid: portable-models (profile={} provider={} ort={})",
                        "验证通过：portable-models（配置={} 执行后端={} ORT={}）",
                        caps.profile,
                        caps.execution_provider,
                        caps.onnxruntime_available
                    )
                );
                let _ = writeln!(stdout, "manifest-sha256: {}", caps.manifest_sha256);
                let _ = writeln!(stdout, "roles: {}", caps.available_roles.join(", "));
            }
            if !valid {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "error: {ort_error}",
                        "错误：ONNX Runtime 动态库不可用（可使用 ORT_DYLIB_PATH 或将 libonnxruntime 放到 xdremux-infer 同级目录）"
                    )
                );
                return CliOutcome::Failure;
            }
            CliOutcome::Success
        }
        Err(error) => {
            if query.json {
                let _ = writeln!(
                    stdout,
                    "{}",
                    json!({
                        "command": "models-verify",
                        "valid": false,
                        "models_dir": config.models_dir.to_string_lossy(),
                        "error": error.to_string(),
                    })
                );
            } else {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
            }
            CliOutcome::Failure
        }
    }
}
