use std::fs;
use std::path::Path;
use std::process::Command;

fn run_with_fake_helper(ort_available: bool) -> (bool, serde_json::Value) {
    let temp = tempfile::tempdir().expect("tempdir");
    let models_dir = temp.path().join("models");
    fs::create_dir_all(&models_dir).expect("models dir");
    fs::write(
        models_dir.join("models.json"),
        b"{\"profiles\":{\"standard\":{}}}\n",
    )
    .expect("models.json");
    let helper = if cfg!(windows) {
        temp.path().join("fake-xdremux-infer.cmd")
    } else {
        temp.path().join("fake-xdremux-infer")
    };
    let schema = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../xdremux-infer/src/protocol.rs"),
    )
    .ok()
    .and_then(|text| {
        text.lines()
            .find(|line| line.contains("INFER_PROTOCOL_SCHEMA_VERSION"))
            .and_then(|line| line.split('=').nth(1))
            .and_then(|rhs| rhs.trim().trim_end_matches(';').parse::<u64>().ok())
    })
    .unwrap_or(1);
    let response = serde_json::json!({
        "schema_version": schema,
        "ok": true,
        "capabilities": {
            "profile": "standard",
            "manifest_sha256": "a".repeat(64),
            "execution_provider": "cpu",
            "onnxruntime_available": ort_available,
            "available_roles": ["person"],
            "research_models_enabled": []
        }
    });
    if cfg!(windows) {
        // Windows CreateProcess cannot execute POSIX #! scripts directly; Rust's
        // std::process::Command runs .cmd files via cmd.exe. Keep the JSON free of
        // cmd.exe metacharacters and use CRLF batch lines.
        let json_line = response.to_string();
        assert!(
            !json_line.contains(['&', '|', '<', '>', '^', '%']),
            "batch stub JSON must not contain cmd.exe metacharacters: {json_line}"
        );
        fs::write(
            &helper,
            format!("@echo off\r\nset /p _line=\r\necho {json_line}\r\n"),
        )
        .expect("write fake cmd helper");
    } else {
        fs::write(
            &helper,
            format!(
                "#!/bin/sh\nIFS= read -r _line\nprintf '%s\\n' '{}'\n",
                response
            ),
        )
        .expect("write fake helper");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_xdremux"))
        .args([
            "models",
            "verify",
            "--models-dir",
            models_dir.to_str().expect("utf8 path"),
            "--json",
        ])
        .env("XDREMUX_INFER", &helper)
        .env_remove("ORT_DYLIB_PATH")
        .output()
        .expect("run xdremux models verify");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON output ({error}): stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.success(), value)
}

#[test]
fn models_verify_fails_when_onnxruntime_is_unavailable() {
    let (success, value) = run_with_fake_helper(false);
    assert!(
        !success,
        "models verify succeeded without ONNX Runtime: {value}"
    );
    assert_eq!(value["valid"], serde_json::json!(false));
    assert_eq!(value["onnxruntime_available"], serde_json::json!(false));
}

#[test]
fn models_verify_succeeds_when_manifest_and_onnxruntime_are_valid() {
    let (success, value) = run_with_fake_helper(true);
    assert!(success, "models verify failed with available ORT: {value}");
    assert_eq!(value["valid"], serde_json::json!(true));
}
