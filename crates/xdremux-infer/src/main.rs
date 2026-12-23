#![forbid(unsafe_code)]

mod manifest;
mod ort_runner;
mod preprocess;
mod protocol;

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use manifest::{audit_profile, load_and_verify_profile};
use ort_runner::OrtRunner;
use protocol::{CapabilitiesPayload, InferRequest, InferResponse, INFER_PROTOCOL_SCHEMA_VERSION};

const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024 * 1024;

fn handle_request(runner: &mut OrtRunner, request: InferRequest) -> InferResponse {
    match request {
        InferRequest::Capabilities {
            models_dir,
            profile,
            allow_research_models,
        } => match load_and_verify_profile(Path::new(&models_dir), &profile, allow_research_models)
        {
            Ok(verified) => InferResponse {
                schema_version: INFER_PROTOCOL_SCHEMA_VERSION,
                ok: true,
                error: None,
                capabilities: Some(CapabilitiesPayload {
                    profile: verified.profile_name,
                    manifest_sha256: verified.manifest_sha256,
                    execution_provider: runner.execution_provider().to_owned(),
                    onnxruntime_available: runner.is_available(),
                    available_roles: verified.files.keys().cloned().collect(),
                    research_models_enabled: verified.research_models_enabled,
                }),
                portrait: None,
                styles_and_texture: None,
            },
            Err(err) => InferResponse::err(err),
        },
        InferRequest::InferPortrait {
            models_dir,
            profile,
            allow_research_models,
            rgb8_path,
            width,
            height,
            need_depth,
            staging_dir,
        } => {
            let verified = match load_and_verify_profile(
                Path::new(&models_dir),
                &profile,
                allow_research_models,
            ) {
                Ok(v) => v,
                Err(err) => return InferResponse::err(err),
            };
            let rgb8 = match fs::read(&rgb8_path) {
                Ok(bytes) => bytes,
                Err(e) => return InferResponse::err(format!("cannot read {rgb8_path}: {e}")),
            };
            match runner.run_portrait(
                &verified,
                &rgb8,
                width,
                height,
                need_depth,
                Path::new(&staging_dir),
            ) {
                Ok(payload) => InferResponse {
                    schema_version: INFER_PROTOCOL_SCHEMA_VERSION,
                    ok: true,
                    error: None,
                    capabilities: None,
                    portrait: Some(payload),
                    styles_and_texture: None,
                },
                Err(err) => InferResponse::err(err),
            }
        }
        InferRequest::InferStylesAndTexture {
            models_dir,
            profile,
            allow_research_models,
            rgb8_path,
            width,
            height,
            staging_dir,
        } => {
            let verified = match load_and_verify_profile(
                Path::new(&models_dir),
                &profile,
                allow_research_models,
            ) {
                Ok(v) => v,
                Err(err) => return InferResponse::err(err),
            };
            let rgb8 = match fs::read(&rgb8_path) {
                Ok(bytes) => bytes,
                Err(e) => return InferResponse::err(format!("cannot read {rgb8_path}: {e}")),
            };
            match runner.run_styles_and_texture(
                &verified,
                &rgb8,
                width,
                height,
                Path::new(&staging_dir),
            ) {
                Ok(payload) => InferResponse {
                    schema_version: INFER_PROTOCOL_SCHEMA_VERSION,
                    ok: true,
                    error: None,
                    capabilities: None,
                    portrait: None,
                    styles_and_texture: Some(payload),
                },
                Err(err) => InferResponse::err(err),
            }
        }
    }
}

fn run_persistent_json_lines() -> ExitCode {
    let mut runner = OrtRunner::new();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(n) if n > MAX_REQUEST_LINE_BYTES => {
                let resp = InferResponse::err("request frame exceeds 8 MiB limit");
                let _ = serde_json::to_writer(&mut writer, &resp);
                let _ = writeln!(writer);
                let _ = writer.flush();
                return ExitCode::FAILURE;
            }
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let response = match serde_json::from_str::<InferRequest>(trimmed) {
                    Ok(request) => handle_request(&mut runner, request),
                    Err(err) => InferResponse::err(format!("invalid request JSON: {err}")),
                };
                if serde_json::to_writer(&mut writer, &response).is_err()
                    || writeln!(writer).is_err()
                    || writer.flush().is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            Err(_) => return ExitCode::FAILURE,
        }
    }
}

fn model_audit_verified(all_roles_ok: bool, ort_available: bool) -> bool {
    all_roles_ok && ort_available
}

fn run_verify_models(args: &[String]) -> ExitCode {
    let mut models_dir: Option<PathBuf> = None;
    let mut profile = "standard".to_owned();
    let mut allow_research = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--models-dir" => {
                if let Some(val) = args.get(i + 1) {
                    models_dir = Some(PathBuf::from(val));
                    i += 2;
                } else {
                    eprintln!("--models-dir requires a path");
                    return ExitCode::from(2);
                }
            }
            "--profile" => {
                if let Some(val) = args.get(i + 1) {
                    profile = val.clone();
                    i += 2;
                } else {
                    eprintln!("--profile requires a name");
                    return ExitCode::from(2);
                }
            }
            "--allow-research-models" => {
                allow_research = true;
                i += 1;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(dir) = models_dir else {
        eprintln!("usage: xdremux-infer verify-models --models-dir <DIR> [--profile standard|high-quality] [--allow-research-models]");
        return ExitCode::from(2);
    };
    let runner = OrtRunner::new();
    match audit_profile(&dir, &profile, allow_research) {
        Ok((manifest_sha256, roles)) => {
            let all_ok = roles.iter().all(|r| r.verified);
            let ort_available = runner.is_available();
            let verified = model_audit_verified(all_ok, ort_available);
            let mut report = serde_json::json!({
                "schema_version": INFER_PROTOCOL_SCHEMA_VERSION,
                "profile": profile,
                "manifest_sha256": manifest_sha256,
                "onnxruntime_available": ort_available,
                "execution_provider": runner.execution_provider(),
                "verified": verified,
                "roles": roles,
            });
            if let Some(reason) = runner.unavailability_reason() {
                report["onnxruntime_error"] = serde_json::Value::String(reason);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            if verified {
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "model verification failed: roles_ok={all_ok}, onnxruntime_available={ort_available}"
                );
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("model verification failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--persistent-json-lines") => run_persistent_json_lines(),
        Some("verify-models") => run_verify_models(&args[1..]),
        Some("--version") | Some("-V") => {
            println!("xdremux-infer {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help") | Some("-h") => {
            println!("xdremux-infer: cross-platform ONNX Runtime observation runner for XDRemux");
            println!("usage:");
            println!("  xdremux-infer --persistent-json-lines");
            println!("  xdremux-infer verify-models --models-dir <DIR> [--profile standard|high-quality] [--allow-research-models]");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("xdremux-infer: cross-platform ONNX Runtime observation runner for XDRemux");
            eprintln!("usage:");
            eprintln!("  xdremux-infer --persistent-json-lines");
            eprintln!("  xdremux-infer verify-models --models-dir <DIR> [--profile standard|high-quality] [--allow-research-models]");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::model_audit_verified;

    #[test]
    fn model_audit_requires_both_matching_hashes_and_onnxruntime() {
        assert!(model_audit_verified(true, true));
        assert!(!model_audit_verified(true, false));
        assert!(!model_audit_verified(false, true));
        assert!(!model_audit_verified(false, false));
    }
}
