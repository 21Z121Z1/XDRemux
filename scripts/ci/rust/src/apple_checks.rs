#![forbid(unsafe_code)]

//! Minimal-Apple-Surface real Apple Framework verifiers (`apple-handshake`,
//! `apple-portrait`, `apple-oppo-portrait`, `apple-styles`, `apple-texture`,
//! `apple-orientation`, `local-accept`) plus native Rust adapter proxies
//! (`internal-vision-guard-proxy`, `internal-texture-observer-proxy`).
//!
//! Replaces `scripts/apple/check_apple_adapter_handshake.sh`,
//! `check_rust_cli_apple_portrait.sh`, `check_rust_cli_oppo_portrait.py`,
//! `check_rust_style_consumer.sh`, `check_live_photo_styles.py`, and
//! `check_texture_styles.py`.
//!
//! Every portable behavioral invariant (batch `-j`, `--resume` provenance
//! isolation, `pair`/`pvt` packaging, `hdr-look`-inside-`.pvt`, atomic rollback,
//! etc.) is verified cross-platform in `crates/xdremux-cli/tests/portable_apple_contracts.rs`.
//! This module exercises each real Apple Framework surface once cleanly per run.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::{repository_root, resolve_commit};
use crate::json::{self, obj, JsonValue};
use crate::process::{output_tail, run_checked, run_command};
use crate::sha256::digest_file_hex;

pub const SCHEMA_VERSION: u32 = 2;
const IDENTITY_STYLE_SHA256: &str =
    "43e0ae73508cc10684d4be708fa1d19f3b55b8de15cb8e3544ef16300db91dbe";

fn is_truthy(v: Option<&JsonValue>) -> bool {
    matches!(v, Some(JsonValue::Bool(true)) | Some(JsonValue::Int(1)))
}

fn require_macos(feature: &str) -> Result<(), String> {
    if env::consts::OS != "macos" {
        return Err(format!("{feature} requires macOS"));
    }
    Ok(())
}

fn temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = env::var_os("RUNNER_TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = base.join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn target_bin(repo: &Path, release: bool, name: &str) -> PathBuf {
    let target_dir = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"));
    target_dir
        .join(if release { "release" } else { "debug" })
        .join(name)
}

fn resolve_adapter(
    repo: &Path,
    explicit: Option<&Path>,
    release: bool,
    skip_build: bool,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if !p.is_file() {
            return Err(format!("missing Apple adapter: {}", p.display()));
        }
        return Ok(p.to_path_buf());
    }
    if let Some(env_path) = env::var_os("XDREMUX_APPLE_ADAPTER") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }
    let env_map = BTreeMap::new();
    let mut build_args = vec!["build"];
    let mut show_args = vec!["build"];
    if release {
        build_args.extend(["-c", "release"]);
        show_args.extend(["-c", "release"]);
    }
    build_args.extend(["--product", "xdremux-apple-adapter"]);
    show_args.push("--show-bin-path");
    if !skip_build {
        run_checked(
            "swift",
            &build_args,
            repo,
            &env_map,
            Some(Duration::from_secs(900)),
        )?;
    }
    let bin_dir = run_checked(
        "swift",
        &show_args,
        repo,
        &env_map,
        Some(Duration::from_secs(60)),
    )?
    .stdout
    .trim()
    .to_owned();
    let adapter = PathBuf::from(bin_dir).join("xdremux-apple-adapter");
    if !adapter.is_file() {
        return Err(format!(
            "missing built Apple adapter: {}",
            adapter.display()
        ));
    }
    Ok(adapter)
}

fn resolve_clis(
    repo: &Path,
    cli_opt: Option<&Path>,
    dev_opt: Option<&Path>,
    release: bool,
    skip_build: bool,
) -> Result<(PathBuf, PathBuf), String> {
    let cli = cli_opt
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_CLI").map(PathBuf::from))
        .unwrap_or_else(|| target_bin(repo, release, "xdremux"));
    let dev = dev_opt
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_DEV_CLI").map(PathBuf::from))
        .unwrap_or_else(|| cli.with_file_name("xdremux-dev"));
    if !skip_build && (!cli.is_file() || !dev.is_file()) {
        let mut args = vec!["build", "--locked"];
        if release {
            args.push("--release");
        }
        args.extend([
            "-p",
            "xdremux-cli",
            "--bin",
            "xdremux",
            "--bin",
            "xdremux-dev",
        ]);
        run_checked(
            "cargo",
            &args,
            repo,
            &BTreeMap::new(),
            Some(Duration::from_secs(1200)),
        )?;
    }
    if !cli.is_file() || !dev.is_file() {
        return Err(format!(
            "missing xdremux binaries: cli={}, dev={}",
            cli.display(),
            dev.display()
        ));
    }
    Ok((cli, dev))
}

fn adapter_one_shot(repo: &Path, adapter: &Path, request: &JsonValue) -> Result<JsonValue, String> {
    let mut payload = request.to_compact_string();
    payload.push('\n');
    let res = run_command(
        adapter.to_string_lossy().as_ref(),
        &[],
        repo,
        &BTreeMap::new(),
        Some(payload.as_bytes()),
        Some(Duration::from_secs(180)),
    );
    if !res.passed() {
        return Err(format!(
            "Apple adapter failed (exit={}): {}",
            res.exit_code,
            output_tail(&res.stderr)
        ));
    }
    json::parse(res.stdout.trim())
}

fn verify_capabilities_response(resp: &JsonValue, label: &str) -> Result<(), String> {
    if resp.get("schema_version").and_then(JsonValue::as_i64) != Some(i64::from(SCHEMA_VERSION)) {
        return Err(format!(
            "{label}: unexpected adapter schema: {}",
            resp.to_compact_string()
        ));
    }
    let mut caps: Vec<&str> = resp
        .get("capabilities")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("{label}: missing capabilities list"))?
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    caps.sort();
    if caps != ["photographic-styles", "portrait"] {
        return Err(format!("{label}: unexpected capabilities: {caps:?}"));
    }
    Ok(())
}

/// `apple-handshake`: verifies one-shot & persistent JSON-lines non-EOF transport,
/// VisionRequestScheduling.swift, and Rust runtime adapter composition reusing `$CARGO_TARGET_DIR`.
pub fn run_apple_handshake(
    adapter_opt: Option<&Path>,
    release: bool,
    skip_build: bool,
) -> Result<(), String> {
    require_macos("apple-handshake")?;
    let repo = repository_root()?;
    let adapter = resolve_adapter(&repo, adapter_opt, release, skip_build)?;

    let cap_req = obj([
        ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
        ("operation", JsonValue::String("capabilities".into())),
    ]);
    let one_shot = adapter_one_shot(&repo, &adapter, &cap_req)?;
    verify_capabilities_response(&one_shot, "one-shot")?;

    // Persistent transport must answer 2 successive requests while stdin stays open.
    let mut child = Command::new(&adapter)
        .arg("--persistent-json-lines")
        .current_dir(&repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn persistent adapter: {e}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    break;
                }
            }
        }
    });

    let mut req_line = cap_req.to_compact_string();
    req_line.push('\n');
    let persistent_res = (|| -> Result<(), String> {
        for idx in 1..=2 {
            stdin
                .write_all(req_line.as_bytes())
                .and_then(|_| stdin.flush())
                .map_err(|e| format!("persistent write {idx} failed: {e}"))?;
            let line = rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| {
                    format!("persistent Apple adapter did not answer request {idx} while stdin remained open")
                })??;
            let resp = json::parse(line.trim())?;
            verify_capabilities_response(&resp, &format!("persistent-{idx}"))?;
        }
        drop(stdin);
        let status = child.wait().map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("persistent Apple adapter exited with {status}"));
        }
        Ok(())
    })();
    if persistent_res.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    persistent_res?;

    let work = temp_dir("xdremux-apple-handshake")?;
    let test_res = (|| -> Result<(), String> {
        let sched_bin = work.join("vision-request-scheduling-regression");
        run_checked(
            "swiftc",
            &[
                "Sources/XDRemuxAppleAdapter/VisionRequestScheduling.swift",
                "scripts/apple/vision_request_scheduler_regression.swift",
                "-o",
                sched_bin.to_string_lossy().as_ref(),
            ],
            &repo,
            &BTreeMap::new(),
            Some(Duration::from_secs(120)),
        )?;
        run_checked(
            sched_bin.to_string_lossy().as_ref(),
            &[],
            &repo,
            &BTreeMap::new(),
            Some(Duration::from_secs(60)),
        )?;

        let input = repo.join("fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg");
        let mut env_map = BTreeMap::new();
        env_map.insert(
            "XDREMUX_APPLE_ADAPTER_TEST_EXECUTABLE".into(),
            adapter.to_string_lossy().into_owned(),
        );
        env_map.insert(
            "XDREMUX_APPLE_ADAPTER_TEST_INPUT".into(),
            input.to_string_lossy().into_owned(),
        );
        // Reuse the workspace CARGO_TARGET_DIR instead of cold-recompiling 84 crates into mktemp!
        run_checked(
            "cargo",
            &[
                "test",
                "--locked",
                "-p",
                "xdremux-runtime",
                "--test",
                "apple_adapter",
                "--test",
                "apple_portrait_rend",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(600)),
        )?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    test_res?;
    println!("PASS Apple adapter handshake (one-shot, persistent JSON-lines, Vision scheduling, runtime composition)");
    Ok(())
}

/// 2. `apple-portrait`: 1× real Vision 5-matte + ImageIO Portrait conversion and readback.
pub fn run_apple_portrait(
    cli_opt: Option<&Path>,
    dev_opt: Option<&Path>,
    adapter_opt: Option<&Path>,
    release: bool,
    skip_build: bool,
) -> Result<(), String> {
    require_macos("apple-portrait")?;
    let repo = repository_root()?;
    let adapter = resolve_adapter(&repo, adapter_opt, release, skip_build)?;
    let (cli, dev) = resolve_clis(&repo, cli_opt, dev_opt, release, skip_build)?;
    let fixture = repo.join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic");
    let work = temp_dir("xdremux-apple-portrait")?;

    let res = (|| -> Result<(), String> {
        let output = work.join("portrait.heic");
        let mut env_map = BTreeMap::new();
        env_map.insert(
            "XDREMUX_APPLE_ADAPTER".into(),
            adapter.to_string_lossy().into_owned(),
        );
        run_checked(
            cli.to_string_lossy().as_ref(),
            &[
                "convert",
                fixture.to_string_lossy().as_ref(),
                "-o",
                output.to_string_lossy().as_ref(),
                "--apple",
                "portrait",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(300)),
        )?;
        run_checked(
            dev.to_string_lossy().as_ref(),
            &["validate", output.to_string_lossy().as_ref()],
            &repo,
            &env_map,
            Some(Duration::from_secs(120)),
        )?;

        let req = obj([
            ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
            (
                "operation",
                JsonValue::String("imageio-auxiliary-facts".into()),
            ),
            (
                "input_path",
                JsonValue::String(output.to_string_lossy().into_owned()),
            ),
        ]);
        let resp = adapter_one_shot(&repo, &adapter, &req)?;
        let aux = resp
            .get("auxiliary")
            .ok_or("missing auxiliary facts from ImageIO")?;
        for key in [
            "iso_gain_map",
            "disparity",
            "portrait_effects_matte",
            "skin_matte",
            "hair_matte",
            "teeth_matte",
            "glasses_matte",
            "focus_metadata",
        ] {
            if aux.get(key) != Some(&JsonValue::Bool(true)) {
                return Err(format!(
                    "missing ImageIO Portrait fact '{key}': {}",
                    aux.to_compact_string()
                ));
            }
        }
        println!("PASS Apple Portrait consumer (1× real Vision 5-matte + ImageIO readback)");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    res
}

/// `apple-oppo-portrait`: 1× real ImageIO/CoreImage `portrait-oppo` via native Rust
/// Vision-forbidding proxy (batch/atomic regressions are verified cross-platform in Rust).
pub fn run_apple_oppo_portrait(
    cli_opt: Option<&Path>,
    dev_opt: Option<&Path>,
    adapter_opt: Option<&Path>,
    release: bool,
    skip_build: bool,
) -> Result<(), String> {
    require_macos("apple-oppo-portrait")?;
    let repo = repository_root()?;
    let adapter = resolve_adapter(&repo, adapter_opt, release, skip_build)?;
    let (cli, dev) = resolve_clis(&repo, cli_opt, dev_opt, release, skip_build)?;
    let self_exe = env::current_exe().map_err(|e| e.to_string())?;
    let work = temp_dir("xdremux-oppo-portrait")?;

    let res = (|| -> Result<(), String> {
        // Tiny POSIX exec shim invoking our own compiled binary in internal-vision-guard-proxy mode.
        let proxy = work.join("vision-guard-proxy");
        let trace = work.join("operations.jsonl");
        let shim = format!(
            "#!/bin/sh\nexec \"{}\" internal-vision-guard-proxy \"$@\"\n",
            self_exe.display()
        );
        fs::write(&proxy, shim).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&proxy, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }

        let mut env_map = BTreeMap::new();
        env_map.insert(
            "XDREMUX_APPLE_ADAPTER".into(),
            proxy.to_string_lossy().into_owned(),
        );
        env_map.insert(
            "XDREMUX_APPLE_ADAPTER_TEST_EXECUTABLE".into(),
            proxy.to_string_lossy().into_owned(),
        );
        env_map.insert(
            "XDREMUX_TEST_REAL_ADAPTER".into(),
            adapter.to_string_lossy().into_owned(),
        );
        env_map.insert(
            "XDREMUX_TEST_OPERATION_TRACE".into(),
            trace.to_string_lossy().into_owned(),
        );

        // 1. Runtime OppoNative preflight + conversion test via proxy.
        run_checked(
            "cargo",
            &[
                "test",
                "--locked",
                "-p",
                "xdremux-runtime",
                "--test",
                "apple_adapter",
                "oppo_native_portrait_preserves_only_available_source_resources",
                "--",
                "--exact",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(300)),
        )?;

        // 2. Real CLI conversion on uhdr-portrait-01.heic through Vision-forbidding proxy.
        let fixture = repo.join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic");
        let output = work.join("oppo-portrait-01.heic");
        run_checked(
            cli.to_string_lossy().as_ref(),
            &[
                "convert",
                fixture.to_string_lossy().as_ref(),
                "-o",
                output.to_string_lossy().as_ref(),
                "--apple",
                "portrait-oppo",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(180)),
        )?;
        run_checked(
            dev.to_string_lossy().as_ref(),
            &["validate", output.to_string_lossy().as_ref()],
            &repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?;

        let req = obj([
            ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
            (
                "operation",
                JsonValue::String("imageio-auxiliary-facts".into()),
            ),
            (
                "input_path",
                JsonValue::String(output.to_string_lossy().into_owned()),
            ),
        ]);
        let resp = adapter_one_shot(&repo, &adapter, &req)?;
        let aux = resp
            .get("auxiliary")
            .ok_or("missing ImageIO auxiliary facts")?;
        for req_true in ["iso_gain_map", "disparity", "focus_metadata"] {
            if aux.get(req_true) != Some(&JsonValue::Bool(true)) {
                return Err(format!(
                    "OPPO portrait missing {req_true}: {}",
                    aux.to_compact_string()
                ));
            }
        }
        for req_false in [
            "portrait_effects_matte",
            "skin_matte",
            "teeth_matte",
            "glasses_matte",
        ] {
            if aux.get(req_false) != Some(&JsonValue::Bool(false)) {
                return Err(format!(
                    "OPPO portrait invented {req_false}: {}",
                    aux.to_compact_string()
                ));
            }
        }

        let ops_text =
            fs::read_to_string(&trace).map_err(|e| format!("missing proxy trace: {e}"))?;
        let ops: Vec<String> = ops_text
            .lines()
            .filter_map(|l| json::parse(l).ok()?.as_str().map(str::to_owned))
            .collect();
        if !ops.iter().any(|op| op == "imageio-write-auxiliary") {
            return Err(format!(
                "expected imageio-write-auxiliary in proxy trace: {ops:?}"
            ));
        }
        if ops
            .iter()
            .any(|op| op.to_ascii_lowercase().contains("vision"))
        {
            return Err(format!(
                "OPPO-native Portrait attempted Vision call: {ops:?}"
            ));
        }
        println!(
            "PASS OPPO-native Portrait (real ImageIO/CoreImage verified with zero Vision calls)"
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    res
}

fn check_imageio_maker_apple_84(
    repo: &Path,
    adapter: &Path,
    heic: &Path,
) -> Result<JsonValue, String> {
    let props_req = obj([
        ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
        (
            "operation",
            JsonValue::String("imageio-image-properties".into()),
        ),
        (
            "input_path",
            JsonValue::String(heic.to_string_lossy().into_owned()),
        ),
    ]);
    let props = adapter_one_shot(repo, adapter, &props_req)?;
    let smart_style = props
        .get("image_properties")
        .and_then(|p| p.get("maker_apple_integer_dictionaries"))
        .and_then(|d| d.get("84"))
        .ok_or_else(|| format!("{}: missing SmartStyle MakerApple 84", heic.display()))?;
    for (idx, expected) in [1_i64, 0, 0, 1, 1, 1, 4, 0].into_iter().enumerate() {
        let key = idx.to_string();
        if smart_style.get(&key).and_then(JsonValue::as_i64) != Some(expected) {
            return Err(format!(
                "{}: ImageIO did not retain MakerApple 84[{key}]=={expected}: {}",
                heic.display(),
                smart_style.to_compact_string()
            ));
        }
    }
    Ok(smart_style.clone())
}

fn verify_still_heif_graph(repo: &Path, dev: &Path, heic: &Path) -> Result<JsonValue, String> {
    let out = run_checked(
        dev.to_string_lossy().as_ref(),
        &[
            "inspect-heif-graph",
            heic.to_string_lossy().as_ref(),
            "--json",
        ],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(60)),
    )?;
    let report = json::parse(&out.stdout)?;
    let items = report
        .get("items")
        .and_then(JsonValue::as_array)
        .ok_or("inspect-heif-graph missing items")?;
    let refs = report
        .get("references")
        .and_then(JsonValue::as_array)
        .ok_or("inspect-heif-graph missing references")?;
    if !items
        .iter()
        .any(|i| i.get("item_type").and_then(JsonValue::as_str) == Some("uri "))
    {
        return Err(format!(
            "{}: Styles output has no URI metadata item",
            heic.display()
        ));
    }
    if !items
        .iter()
        .any(|i| i.get("item_type").and_then(JsonValue::as_str) == Some("grid"))
    {
        return Err(format!(
            "{}: Styles output has no auxiliary grid item",
            heic.display()
        ));
    }
    if refs.is_empty() {
        return Err(format!(
            "{}: Styles output has no item references",
            heic.display()
        ));
    }
    let styles = report
        .get("style_metadata")
        .ok_or_else(|| format!("{}: missing parsed style_metadata", heic.display()))?;
    if styles.get("version").and_then(JsonValue::as_i64) != Some(15) {
        return Err(format!(
            "{}: not v15 Styles carrier: {}",
            heic.display(),
            styles.to_compact_string()
        ));
    }
    if styles.get("key1_bytes").and_then(JsonValue::as_i64) != Some(51840)
        || styles.get("key1_sha256").and_then(JsonValue::as_str) != Some(IDENTITY_STYLE_SHA256)
    {
        return Err(format!(
            "{}: Key 1 must be 51840-byte identity polynomial: {}",
            heic.display(),
            styles.to_compact_string()
        ));
    }
    if styles.get("key3_bytes").and_then(JsonValue::as_i64) != Some(516)
        || styles.get("key3_is_identity_gtc") != Some(&JsonValue::Bool(false))
    {
        return Err(format!(
            "{}: GTC must be 516-byte source-derived curve: {}",
            heic.display(),
            styles.to_compact_string()
        ));
    }
    if styles
        .get("baseline_exposure")
        .and_then(JsonValue::as_f64)
        .unwrap_or(0.0)
        <= 0.0
        || styles
            .get("base_gain")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0)
            <= 0.0
        || styles
            .get("gain_dict_gain")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0)
            <= 0.0
    {
        return Err(format!(
            "{}: invalid source-derived exposure metadata: {}",
            heic.display(),
            styles.to_compact_string()
        ));
    }
    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RationalPts {
    num: i128,
    den: i128,
}

impl RationalPts {
    fn new(num: i128, den: i128) -> Self {
        fn gcd(mut a: i128, mut b: i128) -> i128 {
            while b != 0 {
                let t = a % b;
                a = b;
                b = t;
            }
            a.abs().max(1)
        }
        let g = gcd(num, den);
        Self {
            num: num / g,
            den: den / g,
        }
    }
}

fn parse_time_base(tb: &str) -> Result<(i128, i128), String> {
    let (n, d) = tb
        .split_once('/')
        .ok_or_else(|| format!("invalid ffprobe time_base '{tb}'"))?;
    let num: i128 = n
        .parse()
        .map_err(|_| format!("invalid time_base num '{n}'"))?;
    let den: i128 = d
        .parse()
        .map_err(|_| format!("invalid time_base den '{d}'"))?;
    if den == 0 {
        return Err("zero denominator in time_base".into());
    }
    Ok((num, den))
}

fn ffprobe_movie(repo: &Path, path: &Path, extra: &[&str]) -> Result<JsonValue, String> {
    let mut args: Vec<&str> = vec!["-v", "error"];
    args.extend_from_slice(extra);
    let path_s = path.to_string_lossy().into_owned();
    args.extend([
        "-show_packets",
        "-show_streams",
        "-show_entries",
        "stream=index,codec_name,codec_type,codec_tag_string,profile,color_transfer,color_primaries,time_base:packet=stream_index,pts,dts,duration,data_hash",
        "-show_data_hash",
        "sha256",
        "-of",
        "json",
        &path_s,
    ]);
    let res = run_checked(
        "ffprobe",
        &args,
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(120)),
    )?;
    json::parse(&res.stdout)
}

fn stream_pts(movie: &JsonValue, stream: &JsonValue) -> Result<Vec<RationalPts>, String> {
    let idx = stream
        .get("index")
        .and_then(JsonValue::as_i64)
        .ok_or("stream missing index")?;
    let (tbn, tbd) = parse_time_base(
        stream
            .get("time_base")
            .and_then(JsonValue::as_str)
            .ok_or("stream missing time_base")?,
    )?;
    let packets = movie
        .get("packets")
        .and_then(JsonValue::as_array)
        .ok_or("ffprobe missing packets")?;
    let mut out = Vec::new();
    for p in packets {
        if p.get("stream_index").and_then(JsonValue::as_i64) == Some(idx) {
            let pts = p.get("pts").and_then(JsonValue::as_i64).unwrap_or(0) as i128;
            out.push(RationalPts::new(pts * tbn, tbd));
        }
    }
    out.sort_by(|a, b| (a.num * b.den).cmp(&(b.num * a.den)));
    Ok(out)
}

fn stream_compressed_packets(
    movie: &JsonValue,
    stream: &JsonValue,
) -> Result<Vec<(RationalPts, RationalPts, RationalPts, String)>, String> {
    let idx = stream
        .get("index")
        .and_then(JsonValue::as_i64)
        .ok_or("stream missing index")?;
    let (tbn, tbd) = parse_time_base(
        stream
            .get("time_base")
            .and_then(JsonValue::as_str)
            .ok_or("stream missing time_base")?,
    )?;
    let packets = movie
        .get("packets")
        .and_then(JsonValue::as_array)
        .ok_or("ffprobe missing packets")?;
    let mut out = Vec::new();
    for p in packets {
        if p.get("stream_index").and_then(JsonValue::as_i64) == Some(idx) {
            let pts = RationalPts::new(
                p.get("pts").and_then(JsonValue::as_i64).unwrap_or(0) as i128 * tbn,
                tbd,
            );
            let dts = RationalPts::new(
                p.get("dts").and_then(JsonValue::as_i64).unwrap_or(0) as i128 * tbn,
                tbd,
            );
            let dur = RationalPts::new(
                p.get("duration").and_then(JsonValue::as_i64).unwrap_or(0) as i128 * tbn,
                tbd,
            );
            let hash = p
                .get("data_hash")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned();
            out.push((pts, dts, dur, hash));
        }
    }
    Ok(out)
}

fn main_stream<'a>(movie: &'a JsonValue, kind: &str) -> Result<&'a JsonValue, String> {
    movie
        .get("streams")
        .and_then(JsonValue::as_array)
        .ok_or("ffprobe missing streams")?
        .iter()
        .find(|s| s.get("codec_type").and_then(JsonValue::as_str) == Some(kind))
        .ok_or_else(|| format!("missing {kind} stream in movie"))
}

fn is_hlg_stream(stream: &JsonValue) -> bool {
    stream.get("codec_name").and_then(JsonValue::as_str) == Some("hevc")
        && stream.get("profile").and_then(JsonValue::as_str) == Some("Main 10")
        && stream.get("color_transfer").and_then(JsonValue::as_str) == Some("arib-std-b67")
        && stream.get("color_primaries").and_then(JsonValue::as_str) == Some("bt2020")
}

fn frame_plane_rmse(first: &[JsonValue], second: &[JsonValue], plane: &str) -> Result<f64, String> {
    if first.len() != second.len() {
        return Err("frame count mismatch computing RMSE".into());
    }
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for (a, b) in first.iter().zip(second.iter()) {
        if let (Some(va), Some(vb)) = (
            a.get(plane).and_then(JsonValue::as_array),
            b.get(plane).and_then(JsonValue::as_array),
        ) {
            for (x, y) in va.iter().zip(vb.iter()) {
                let dx = x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0);
                sum_sq += dx * dx;
                count += 1;
            }
        }
    }
    if count == 0 {
        return Err(format!("no samples for plane '{plane}'"));
    }
    Ok((sum_sq / count as f64).sqrt())
}

fn verify_live_style_probe(
    repo: &Path,
    work: &Path,
    cover: &Path,
    movie: &Path,
    timeline: Option<&[RationalPts]>,
    have_ffprobe: bool,
    require_semantic_candidates: bool,
) -> Result<(), String> {
    let probe = work.join("live-style-headless");
    let src = repo.join("scripts/apple/live_style_headless.m");
    run_checked(
        "xcrun",
        &[
            "clang",
            "-O2",
            "-fobjc-arc",
            "-Wno-deprecated-declarations",
            src.to_string_lossy().as_ref(),
            "-o",
            probe.to_string_lossy().as_ref(),
            "-lz",
            "-framework",
            "Foundation",
            "-framework",
            "AVFoundation",
            "-framework",
            "CoreGraphics",
            "-framework",
            "CoreMedia",
            "-framework",
            "CoreVideo",
            "-framework",
            "ImageIO",
        ],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(120)),
    )?;

    let cap_out = run_checked(
        probe.to_string_lossy().as_ref(),
        &["--probe-style-capability"],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(60)),
    )?;
    let capability = json::parse(&cap_out.stdout)?;
    let supported = capability.get("semanticStyleSupported") == Some(&JsonValue::Bool(true));

    if require_semantic_candidates && !supported {
        let reason = capability
            .get("reason")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        return Err(format!(
            "semantic candidates were explicitly required, but Photos SemanticStyle recipe admission is unsupported on this host: {reason}"
        ));
    }

    if !supported {
        let reason = capability
            .get("reason")
            .and_then(JsonValue::as_str)
            .unwrap_or("NUError Code=9 Unsupported adjustment 'SemanticStyle'");
        eprintln!(
            "Photos SemanticStyle editor admission UNSUPPORTED_ON_HOST ({reason}); \
             headless Tone/Color/save admission remains UNVERIFIED on this host while native readback, \
             auxiliary track structure, PTS and compressed video/AAC invariance checks above all passed"
        );
        return Ok(());
    }

    let run_preview =
        |tone: &str, color: &str, enabled: &str, texture: &str| -> Result<JsonValue, String> {
            let out = run_checked(
                probe.to_string_lossy().as_ref(),
                &[
                    cover.to_string_lossy().as_ref(),
                    movie.to_string_lossy().as_ref(),
                    tone,
                    color,
                    enabled,
                    texture,
                ],
                repo,
                &BTreeMap::new(),
                Some(Duration::from_secs(180)),
            )?;
            let parsed = json::parse(&out.stdout)?;
            if parsed.get("photographicStyles") != Some(&JsonValue::Bool(true))
                || parsed.get("textureStyles") != Some(&JsonValue::Bool(true))
            {
                return Err("Photos did not admit both Styles resources".into());
            }
            if parsed.get("compositor").and_then(JsonValue::as_str)
                != Some("NUVideoPlaybackCompositorHDR")
            {
                return Err("Photos did not select NUVideoPlaybackCompositorHDR".into());
            }
            let frames = parsed
                .get("frames")
                .and_then(JsonValue::as_array)
                .ok_or("probe missing frames")?;
            if let Some(expected_tl) = timeline {
                let actual_tl: Vec<RationalPts> = frames
                    .iter()
                    .filter_map(|f| {
                        let arr = f.get("pts")?.as_array()?;
                        Some(RationalPts::new(
                            arr.first()?.as_i64()? as i128,
                            arr.get(1)?.as_i64()? as i128,
                        ))
                    })
                    .collect();
                if actual_tl != expected_tl {
                    return Err("preview PTS differ from source video".into());
                }
            }
            for f in frames {
                if f.get("transfer").and_then(JsonValue::as_str) != Some("ITU_R_2100_HLG")
                    || f.get("primaries").and_then(JsonValue::as_str) != Some("ITU_R_2020")
                {
                    return Err("rendered preview frame lost HLG or BT.2020".into());
                }
            }
            Ok(parsed)
        };

    let tone_up = run_preview("0.25", "0.0", "1", "-")?;
    let controls = tone_up
        .get("movieStyleControls")
        .ok_or("missing movieStyleControls")?;
    for (k, expected) in [
        ("bypassed", 1.0_f64),
        ("cast", 1.0),
        ("tone", 0.0),
        ("color", 0.0),
        ("intensity", 1.0),
    ] {
        let actual = controls
            .get(k)
            .and_then(JsonValue::as_f64)
            .ok_or_else(|| format!("missing control {k}"))?;
        if (actual - expected).abs() >= 1e-6 {
            return Err(format!("saved {k} differs from {expected}: {actual}"));
        }
    }

    if require_semantic_candidates {
        let windows = tone_up
            .get("semanticStyleCandidates")
            .and_then(|c| c.get("windowsWithCandidates"))
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        if windows <= 0 {
            return Err(format!(
                "expected active PISemanticStyleLearnNode candidates, got windowsWithCandidates={windows}"
            ));
        }
    }

    let tone_down = run_preview("-0.25", "0.0", "1", "-")?;
    let color_up = run_preview("0.0", "0.35", "1", "-")?;
    let color_down = run_preview("0.0", "-0.35", "1", "-")?;
    let off = run_preview("0.0", "0.0", "0", "-")?;
    let _neutral = run_preview("0.0", "0.0", "1", "-")?;
    let glowy = run_preview("0.0", "0.0", "0", "Glowy")?;

    let f_up = tone_up.get("frames").and_then(JsonValue::as_array).unwrap();
    let f_down = tone_down
        .get("frames")
        .and_then(JsonValue::as_array)
        .unwrap();
    let f_cup = color_up
        .get("frames")
        .and_then(JsonValue::as_array)
        .unwrap();
    let f_cdown = color_down
        .get("frames")
        .and_then(JsonValue::as_array)
        .unwrap();
    let tone_rmse = frame_plane_rmse(f_up, f_down, "y")?;
    let color_rmse = frame_plane_rmse(f_cup, f_cdown, "uv")?;
    if tone_rmse <= 2.0 || color_rmse <= 2.0 {
        return Err(format!(
            "Tone ({tone_rmse:.2}) or Color ({color_rmse:.2}) did not affect rendered video"
        ));
    }

    let shadows: Vec<f64> = f_up
        .iter()
        .take(72)
        .filter_map(|f| f.get("shadow").and_then(JsonValue::as_f64))
        .collect();
    let even: Vec<f64> = shadows.iter().step_by(2).copied().collect();
    let odd: Vec<f64> = shadows.iter().skip(1).step_by(2).copied().collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let parity_delta = (mean(&even) - mean(&odd)).abs();
    if parity_delta >= 1.0 {
        return Err(format!(
            "fixture shows alternating shadow brightness ({parity_delta:.3})"
        ));
    }

    let glowy_y = frame_plane_rmse(
        glowy.get("frames").and_then(JsonValue::as_array).unwrap(),
        off.get("frames").and_then(JsonValue::as_array).unwrap(),
        "y",
    )?;

    let export = work.join("edited.mov");
    run_checked(
        probe.to_string_lossy().as_ref(),
        &[
            cover.to_string_lossy().as_ref(),
            movie.to_string_lossy().as_ref(),
            "0.25",
            "0.1",
            "1",
            "-",
            export.to_string_lossy().as_ref(),
        ],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(180)),
    )?;
    if fs::metadata(&export).map(|m| m.len()).unwrap_or(0) == 0 {
        return Err("Photos export did not write edited.mov".into());
    }
    if have_ffprobe {
        let saved = ffprobe_movie(repo, &export, &[])?;
        let saved_v = main_stream(&saved, "video")?;
        if !is_hlg_stream(saved_v) {
            return Err("Photos export lost HLG video profile".into());
        }
        if let Some(expected_tl) = timeline {
            if stream_pts(&saved, saved_v)? != expected_tl {
                return Err("Photos export lost video timestamps".into());
            }
        }
        let raw_orig = ffprobe_movie(
            repo,
            movie,
            &["-ignore_editlist", "1", "-select_streams", "a:0"],
        )?;
        let raw_exp = ffprobe_movie(
            repo,
            &export,
            &["-ignore_editlist", "1", "-select_streams", "a:0"],
        )?;
        let hashes = |m: &JsonValue| -> Vec<String> {
            m.get("packets")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            p.get("data_hash")
                                .and_then(JsonValue::as_str)
                                .map(str::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        if hashes(&raw_exp) != hashes(&raw_orig) {
            return Err("Photos export did not pass through original AAC packets".into());
        }
    }
    println!(
        "PASS Photos headless SemanticStyle verified (tone_rmse={tone_rmse:.2}, color_rmse={color_rmse:.2}, parity_delta={parity_delta:.3}, glowy_y={glowy_y:.2})"
    );
    Ok(())
}

/// 4. `apple-styles`: minimal irreducible real Apple Styles surface:
/// - Single consolidated native `xdremux-runtime` test run (HDR Log VideoToolbox roundtrip + native_ + native_scene_)
/// - VideoToolbox RGB16 Main10 color-tag probe
/// - 1× real release still Styles+Texture (`uhdr-master-v2-01.heic`) -> ImageIO MakerNote 84 / aux / gain map / v15 audit + acceptance artifact
/// - 1× real release 89-frame Live Photo Mode A PVT (`coloros16-dualstream-ultrahdr-01.jpg`) -> native readback + aux tracks + ffprobe PTS/AAC invariance + `live_style_headless.m`
pub fn run_apple_styles(
    cli_opt: Option<&Path>,
    dev_opt: Option<&Path>,
    adapter_opt: Option<&Path>,
    release: bool,
    skip_build: bool,
    require_semantic_candidates: bool,
) -> Result<(), String> {
    require_macos("apple-styles")?;
    let repo = repository_root()?;
    let adapter = resolve_adapter(&repo, adapter_opt, release, skip_build)?;
    let (cli, dev) = resolve_clis(&repo, cli_opt, dev_opt, release, skip_build)?;
    let work = temp_dir("xdremux-apple-styles")?;

    let res = (|| -> Result<(), String> {
        let thumb_report_dir = work.join("thumbnail-report");
        fs::create_dir_all(&thumb_report_dir).map_err(|e| e.to_string())?;
        let mut test_env = BTreeMap::new();
        test_env.insert(
            "XDREMUX_APPLE_ADAPTER_TEST_EXECUTABLE".into(),
            adapter.to_string_lossy().into_owned(),
        );
        test_env.insert(
            "XDREMUX_TEST_STYLES_REPORT".into(),
            thumb_report_dir.to_string_lossy().into_owned(),
        );

        // 1. Single consolidated native Styles runtime test pass (all 3 filter sets in ONE invocation).
        run_checked(
            "cargo",
            &[
                "test",
                "--locked",
                "-p",
                "xdremux-runtime",
                "--lib",
                "--",
                "real_styles_thumbnail_round_trips_hdr_log_through_videotoolbox",
                "apple_styles::tests::native_",
                "style_reconstruction::tests::native_scene_",
                "--nocapture",
            ],
            &repo,
            &test_env,
            Some(Duration::from_secs(600)),
        )?;

        // 2. VideoToolbox RGB16 Main10 color-tag probe.
        let raw_probe = work.join("color-probe-rgb16.bin");
        let mut raw_bytes = Vec::with_capacity(64 * 64 * 6);
        for _ in 0..(64 * 64) {
            raw_bytes.extend_from_slice(&[0x00, 0x80, 0x00, 0x80, 0x00, 0x80]);
        }
        fs::write(&raw_probe, &raw_bytes).map_err(|e| e.to_string())?;
        let probe_hevc = work.join("color-probe.hevc");
        let probe_hvcc = work.join("color-probe.hvcc");
        let vt_req = obj([
            ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
            (
                "operation",
                JsonValue::String("videotoolbox-encode-main10".into()),
            ),
            (
                "input_path",
                JsonValue::String(raw_probe.to_string_lossy().into_owned()),
            ),
            (
                "output_path",
                JsonValue::String(probe_hevc.to_string_lossy().into_owned()),
            ),
            (
                "video_toolbox_main10",
                obj([
                    ("raw_width", JsonValue::Int(64)),
                    ("raw_height", JsonValue::Int(64)),
                    ("raw_bytes_per_row", JsonValue::Int(384)),
                    ("raw_component_bits", JsonValue::Int(16)),
                    ("quality", JsonValue::Number(0.85)),
                    (
                        "hvcc_path",
                        JsonValue::String(probe_hvcc.to_string_lossy().into_owned()),
                    ),
                ]),
            ),
        ]);
        let vt_resp = adapter_one_shot(&repo, &adapter, &vt_req)?;
        let vt_facts = vt_resp
            .get("video_toolbox_main10")
            .ok_or("missing video_toolbox_main10 response")?;
        for field in ["color_primaries", "transfer_function", "ycbcr_matrix"] {
            let val = vt_facts
                .get(field)
                .and_then(JsonValue::as_str)
                .unwrap_or("<unspecified>");
            println!("styles-main10-observed-{field}={val}");
        }
        if fs::metadata(&probe_hevc).map(|m| m.len()).unwrap_or(0) == 0
            || fs::metadata(&probe_hvcc).map(|m| m.len()).unwrap_or(0) == 0
        {
            return Err("VideoToolbox RGB16 probe wrote empty hevc or hvcc".into());
        }

        // 3. 1× real release still Styles+Texture conversion (`uhdr-master-v2-01.heic`).
        let mut run_env = BTreeMap::new();
        run_env.insert(
            "XDREMUX_APPLE_ADAPTER".into(),
            adapter.to_string_lossy().into_owned(),
        );
        let master_fixture = repo.join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-master-v2-01.heic");
        let acceptance_env = env::var_os("XDREMUX_STYLES_ACCEPTANCE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let still_target = if let Some(ref acc) = acceptance_env {
            fs::create_dir_all(acc).map_err(|e| e.to_string())?;
            let p = acc.join("uhdr-master-v2-01-apple-styles-v15.heic");
            if p.exists() {
                let _ = fs::remove_file(&p);
            }
            p
        } else {
            work.join("uhdr-master-v2-01-apple-styles-v15.heic")
        };

        run_checked(
            cli.to_string_lossy().as_ref(),
            &[
                "convert",
                master_fixture.to_string_lossy().as_ref(),
                "-o",
                still_target.to_string_lossy().as_ref(),
                "--apple",
                "styles",
            ],
            &repo,
            &run_env,
            Some(Duration::from_secs(300)),
        )?;
        run_checked(
            dev.to_string_lossy().as_ref(),
            &[
                "validate",
                still_target.to_string_lossy().as_ref(),
                "--apple-styles",
            ],
            &repo,
            &run_env,
            Some(Duration::from_secs(120)),
        )?;
        let _maker84 = check_imageio_maker_apple_84(&repo, &adapter, &still_target)?;
        let aux_req = obj([
            ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
            (
                "operation",
                JsonValue::String("imageio-auxiliary-facts".into()),
            ),
            (
                "input_path",
                JsonValue::String(still_target.to_string_lossy().into_owned()),
            ),
        ]);
        let aux = adapter_one_shot(&repo, &adapter, &aux_req)?;
        if aux.get("auxiliary").and_then(|a| a.get("iso_gain_map")) != Some(&JsonValue::Bool(true))
        {
            return Err("still Styles output missing ImageIO iso_gain_map".into());
        }
        let gm_req = obj([
            ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
            (
                "operation",
                JsonValue::String("imageio-gain-map-facts".into()),
            ),
            (
                "input_path",
                JsonValue::String(still_target.to_string_lossy().into_owned()),
            ),
        ]);
        let gm = adapter_one_shot(&repo, &adapter, &gm_req)?;
        let gm_w = gm
            .get("gain_map")
            .and_then(|g| g.get("width"))
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        let gm_h = gm
            .get("gain_map")
            .and_then(|g| g.get("height"))
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        if gm_w <= 0 || gm_h <= 0 {
            return Err("invalid ImageIO gain_map dimensions on still Styles output".into());
        }
        let _graph = verify_still_heif_graph(&repo, &dev, &still_target)?;
        println!(
            "v15-product-diagnostic: file={} sha256={} gain_map={}x{} Photos Tone/Color admission remains UNVERIFIED",
            still_target.file_name().unwrap_or_default().to_string_lossy(),
            digest_file_hex(&still_target).map_err(|e| e.to_string())?,
            gm_w,
            gm_h,
        );

        if let Some(ref acc) = acceptance_env {
            let src_report = thumb_report_dir.join("linear-thumbnail-roundtrip.json");
            let dst_report = acc.join("linear-thumbnail-roundtrip.json");
            fs::copy(&src_report, &dst_report)
                .map_err(|e| format!("cannot copy {}: {e}", src_report.display()))?;
            let entries: Vec<_> = fs::read_dir(acc)
                .map_err(|e| e.to_string())?
                .filter_map(|e| e.ok())
                .collect();
            if entries.len() != 2 || !still_target.is_file() || !dst_report.is_file() {
                return Err("Only the final diagnostic HEIC and native thumbnail report may enter XDREMUX_STYLES_ACCEPTANCE_DIR".into());
            }
        }

        // 4. 1× real release 89-frame Live Photo Mode A PVT conversion + plain baseline comparison.
        let live_fixture =
            repo.join("fixtures/motion-photo/oppo/coloros16-dualstream-ultrahdr-01.jpg");
        let base_heic = work.join("base.heic");
        let styled_pvt = work.join("styled.pvt");

        // Run plain pair conversion (pure Rust, ~2s) concurrently with the single real 89-frame Apple Vision+VT PVT conversion.
        thread::scope(|scope| {
            let r = &repo;
            let c = &cli;
            let f = &live_fixture;
            let bh = &base_heic;
            let sp = &styled_pvt;
            let env_ref = &run_env;
            let t_plain = scope.spawn(move || {
                run_checked(
                    c.to_string_lossy().as_ref(),
                    &[
                        "convert",
                        f.to_string_lossy().as_ref(),
                        "--motion-format",
                        "pair",
                        "-o",
                        bh.to_string_lossy().as_ref(),
                    ],
                    r,
                    env_ref,
                    Some(Duration::from_secs(180)),
                )
            });
            let t_styled = scope.spawn(move || {
                run_checked(
                    c.to_string_lossy().as_ref(),
                    &[
                        "convert",
                        f.to_string_lossy().as_ref(),
                        "--motion-format",
                        "pvt",
                        "-o",
                        sp.to_string_lossy().as_ref(),
                        "--apple",
                        "styles",
                    ],
                    r,
                    env_ref,
                    Some(Duration::from_secs(420)),
                )
            });
            t_plain
                .join()
                .map_err(|_| "plain live thread panicked".to_owned())??;
            t_styled
                .join()
                .map_err(|_| "styled live thread panicked".to_owned())??;
            Ok::<(), String>(())
        })?;

        let cover = styled_pvt.join("styled.heic");
        let movie = styled_pvt.join("styled.mov");
        let base_mov = base_heic.with_extension("mov");

        let val = json::parse(
            &run_checked(
                dev.to_string_lossy().as_ref(),
                &["validate", "--json", cover.to_string_lossy().as_ref()],
                &repo,
                &run_env,
                Some(Duration::from_secs(60)),
            )?
            .stdout,
        )?;
        if val.get("valid") != Some(&JsonValue::Bool(true))
            || val.get("kind").and_then(JsonValue::as_str) != Some("live-photo")
        {
            return Err("Live Photo PVT did not validate as live-photo".into());
        }
        let native_val = json::parse(
            &run_checked(
                dev.to_string_lossy().as_ref(),
                &[
                    "validate",
                    "--json",
                    "--apple-styles",
                    "--inference-backend",
                    "apple",
                    cover.to_string_lossy().as_ref(),
                ],
                &repo,
                &run_env,
                Some(Duration::from_secs(120)),
            )?
            .stdout,
        )?;
        if native_val.get("valid") != Some(&JsonValue::Bool(true))
            || native_val.get("evidence_class").and_then(JsonValue::as_str)
                != Some("native-framework")
        {
            return Err(
                "Live Photo PVT cover did not pass native-framework Styles readback".into(),
            );
        }

        // Inspect auxiliary tracks & Mode A zero-Key-1 invariant.
        let bench_inspect = json::parse(
            &run_checked(
                dev.to_string_lossy().as_ref(),
                &[
                    "live-style-bench",
                    "inspect",
                    movie.to_string_lossy().as_ref(),
                ],
                &repo,
                &run_env,
                Some(Duration::from_secs(60)),
            )?
            .stdout,
        )?;
        let primary_id = bench_inspect
            .get("primary_track_id")
            .and_then(JsonValue::as_i64)
            .ok_or("live-style-bench missing primary_track_id")?;
        let aux_tracks = bench_inspect
            .get("aux_tracks")
            .and_then(JsonValue::as_array)
            .ok_or("live-style-bench missing aux_tracks")?;
        let tag_suffixes: BTreeSet<&str> = aux_tracks
            .iter()
            .filter_map(|t| t.get("tag")?.as_str()?.rsplit('.').next())
            .collect();
        let expected_tags: BTreeSet<&str> =
            ["smart-style-linear-thumbnail", "person", "skin", "sky"]
                .into_iter()
                .collect();
        if aux_tracks.len() != 4 || tag_suffixes != expected_tags {
            return Err(format!("unexpected Mode A aux tracks: {tag_suffixes:?}"));
        }
        if !aux_tracks.iter().all(|t| {
            t.get("sample_count").and_then(JsonValue::as_i64) == Some(89)
                && t.get("vmap_target").and_then(JsonValue::as_i64) == Some(primary_id)
        }) {
            return Err("incomplete or unpaired Mode A Styles auxiliary tracks".into());
        }
        if bench_inspect
            .get("smartstyle_frame_count")
            .and_then(JsonValue::as_i64)
            != Some(89)
            || bench_inspect
                .get("texture_frame_count")
                .and_then(JsonValue::as_i64)
                != Some(89)
        {
            return Err("Style and Texture timed metadata must cover all 89 frames".into());
        }
        if bench_inspect
            .get("key1_byte_lengths")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            return Err("Mode A must not carry reverse Key 1 coefficient".into());
        }

        // ffprobe PTS / HLG / bit-identical video+AAC check (when ffprobe is installed).
        let have_ffprobe = run_command(
            "ffprobe",
            &["-version".into()],
            &repo,
            &BTreeMap::new(),
            None,
            Some(Duration::from_secs(10)),
        )
        .passed();
        let timeline = if have_ffprobe {
            let base_p = ffprobe_movie(&repo, &base_mov, &[])?;
            let styled_p = ffprobe_movie(&repo, &movie, &[])?;
            let video = main_stream(&styled_p, "video")?;
            let tl = stream_pts(&styled_p, video)?;
            if !is_hlg_stream(video) || tl.len() != 89 {
                return Err("converted Live Photo primary video lost HLG or 89 frames".into());
            }
            for kind in ["video", "audio"] {
                let s_pkts = stream_compressed_packets(&styled_p, main_stream(&styled_p, kind)?)?;
                let b_pkts = stream_compressed_packets(&base_p, main_stream(&base_p, kind)?)?;
                if s_pkts != b_pkts {
                    return Err(format!(
                        "{kind} compressed packets or timestamps changed when generating Styles"
                    ));
                }
            }
            let streams = styled_p
                .get("streams")
                .and_then(JsonValue::as_array)
                .unwrap();
            let mut hvc1_aligned = Vec::new();
            let mut mebx_aligned = Vec::new();
            for s in streams {
                if stream_pts(&styled_p, s)? == tl {
                    match s.get("codec_tag_string").and_then(JsonValue::as_str) {
                        Some("hvc1") => hvc1_aligned.push(s),
                        Some("mebx") => mebx_aligned.push(s),
                        _ => {}
                    }
                }
            }
            if hvc1_aligned.len() < 2 || mebx_aligned.len() != 2 {
                return Err(format!(
                    "aligned Styles tracks incomplete: hvc1={}, mebx={}",
                    hvc1_aligned.len(),
                    mebx_aligned.len()
                ));
            }
            for reference in [hvc1_aligned[1], mebx_aligned[0]] {
                let hashes: BTreeSet<String> = stream_compressed_packets(&styled_p, reference)?
                    .into_iter()
                    .map(|(_, _, _, h)| h)
                    .collect();
                if hashes.len() <= 1 {
                    return Err(
                        "frame-derived thumbnail or tone curve did not vary over the 89-frame clip"
                            .into(),
                    );
                }
            }
            Some(tl)
        } else {
            None
        };

        verify_live_style_probe(
            &repo,
            &work,
            &cover,
            &movie,
            timeline.as_deref(),
            have_ffprobe,
            require_semantic_candidates,
        )?;
        println!("PASS Apple Styles consumer (native unit tests, RGB16 VT probe, 1× still v15, 1× 89-frame Live Photo Mode A)");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    res
}

/// `apple-texture`: 2× concurrent real `XDTextureNative` SPI conversions (`uhdr-portrait-02`
/// person-bearing + `lhdr-v2-01` zero-person, or all fixtures with `--all-fixtures`), with
/// native Rust observer proxy + `texture-readback` + ImageIO person-matte check + `result.json`.
pub fn run_apple_texture(
    cli_opt: Option<&Path>,
    dev_opt: Option<&Path>,
    adapter_opt: Option<&Path>,
    output_dir: Option<&Path>,
    release: bool,
    skip_build: bool,
    all_fixtures: bool,
) -> Result<(), String> {
    require_macos("apple-texture")?;
    let repo = repository_root()?;
    let head = resolve_commit(&repo, "HEAD")?;
    let adapter = resolve_adapter(&repo, adapter_opt, release, skip_build)?;
    let (cli, dev) = resolve_clis(&repo, cli_opt, dev_opt, release, skip_build)?;
    let self_exe = env::current_exe().map_err(|e| e.to_string())?;

    let out = match output_dir {
        Some(p) => {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
            fs::canonicalize(p).map_err(|e| e.to_string())?
        }
        None => temp_dir("xdremux-texture")?,
    };
    let observations = out.join("native");
    fs::create_dir_all(&observations).map_err(|e| e.to_string())?;

    let observer = out.join("observe-adapter");
    let shim = format!(
        "#!/bin/sh\nexec \"{}\" internal-texture-observer-proxy \"$@\"\n",
        self_exe.display()
    );
    fs::write(&observer, shim).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&observer, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }

    let manifest = load_fixture_sha256_manifest(&repo)?;
    let fixtures: Vec<PathBuf> = if all_fixtures {
        let mut all = Vec::new();
        collect_heic_files(&repo.join("fixtures/proxdr"), &mut all)?;
        all.sort();
        all
    } else {
        vec![
            repo.join("fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-02.heic"),
            repo.join("fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-01.heic"),
        ]
    };

    let mut base_env = BTreeMap::new();
    base_env.insert(
        "XDREMUX_APPLE_ADAPTER".into(),
        observer.to_string_lossy().into_owned(),
    );
    base_env.insert(
        "XDREMUX_REAL_TEXTURE_ADAPTER".into(),
        adapter.to_string_lossy().into_owned(),
    );
    base_env.insert(
        "XDREMUX_TEXTURE_OBSERVATIONS".into(),
        observations.to_string_lossy().into_owned(),
    );

    let cases_res: Result<Vec<JsonValue>, String> = thread::scope(|scope| {
        let mut handles = Vec::new();
        for fixture in &fixtures {
            let repo = &repo;
            let cli = &cli;
            let dev = &dev;
            let adapter = &adapter;
            let out = &out;
            let manifest = &manifest;
            let env_map = &base_env;
            handles.push(scope.spawn(move || -> Result<JsonValue, String> {
                let rel_to_fixtures = fixture
                    .strip_prefix(repo.join("fixtures"))
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                let actual_sha = digest_file_hex(fixture).map_err(|e| e.to_string())?;
                if manifest.get(&rel_to_fixtures).map(String::as_str) != Some(actual_sha.as_str()) {
                    return Err(format!("fixture checksum mismatch: {rel_to_fixtures}"));
                }
                let parent_name = fixture
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("case");
                let stem = fixture
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("fixture");
                let case_dir = out.join(format!("{parent_name}__{stem}"));
                fs::create_dir_all(&case_dir).map_err(|e| e.to_string())?;
                let baseline = case_dir.join("standard-hdr.heic");
                let styled = case_dir.join("styles-texture.heic");

                run_checked(
                    cli.to_string_lossy().as_ref(),
                    &[
                        "convert",
                        fixture.to_string_lossy().as_ref(),
                        "-o",
                        baseline.to_string_lossy().as_ref(),
                    ],
                    repo,
                    env_map,
                    Some(Duration::from_secs(300)),
                )?;
                run_checked(
                    cli.to_string_lossy().as_ref(),
                    &[
                        "convert",
                        fixture.to_string_lossy().as_ref(),
                        "-o",
                        styled.to_string_lossy().as_ref(),
                        "--apple",
                        "styles",
                    ],
                    repo,
                    env_map,
                    Some(Duration::from_secs(300)),
                )?;
                run_checked(
                    dev.to_string_lossy().as_ref(),
                    &[
                        "validate",
                        styled.to_string_lossy().as_ref(),
                        "--apple-styles",
                    ],
                    repo,
                    env_map,
                    Some(Duration::from_secs(120)),
                )?;
                let reject = run_command(
                    dev.to_string_lossy().as_ref(),
                    &[
                        "validate".into(),
                        baseline.to_string_lossy().into_owned(),
                        "--apple-styles".into(),
                    ],
                    repo,
                    env_map,
                    None,
                    Some(Duration::from_secs(60)),
                );
                if reject.passed() {
                    return Err(format!(
                        "plain baseline unexpectedly passed --apple-styles: {rel_to_fixtures}"
                    ));
                }

                let base_graph = json::parse(
                    &run_checked(
                        dev.to_string_lossy().as_ref(),
                        &[
                            "inspect-heif-graph",
                            baseline.to_string_lossy().as_ref(),
                            "--json",
                        ],
                        repo,
                        &BTreeMap::new(),
                        Some(Duration::from_secs(60)),
                    )?
                    .stdout,
                )?;
                let styled_graph = verify_still_heif_graph(repo, dev, &styled)?;
                if base_graph.get("texture_metadata") != Some(&JsonValue::Null) {
                    return Err("plain baseline must not contain texture_metadata".into());
                }
                let tex = styled_graph
                    .get("texture_metadata")
                    .filter(|v| !matches!(v, JsonValue::Null))
                    .ok_or("styled output missing texture_metadata")?;
                if tex.get("version").and_then(JsonValue::as_i64) != Some(3)
                    || tex.get("preset").and_then(JsonValue::as_str) != Some("Standard")
                {
                    return Err(format!(
                        "invalid Texture v3 metadata: {}",
                        tex.to_compact_string()
                    ));
                }

                // Verify primary + Gain Map hvc1 payloads preserved from baseline.
                let hvc1_counts = |graph: &JsonValue| -> BTreeMap<String, usize> {
                    let mut m = BTreeMap::new();
                    if let Some(items) = graph.get("items").and_then(JsonValue::as_array) {
                        for item in items {
                            if item.get("item_type").and_then(JsonValue::as_str) == Some("hvc1") {
                                if let Some(sha) =
                                    item.get("payload_sha256").and_then(JsonValue::as_str)
                                {
                                    *m.entry(sha.to_owned()).or_insert(0) += 1;
                                }
                            }
                        }
                    }
                    m
                };
                let base_hvc1 = hvc1_counts(&base_graph);
                let styled_hvc1 = hvc1_counts(&styled_graph);
                for (sha, count) in &base_hvc1 {
                    if styled_hvc1.get(sha).copied().unwrap_or(0) < *count {
                        return Err(format!("primary or Gain Map HEVC payload changed: {sha}"));
                    }
                }

                // Real native texture-readback via Apple adapter.
                let readback_path = case_dir.join("readback.json");
                let rb_req = obj([
                    ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
                    ("operation", JsonValue::String("texture-readback".into())),
                    (
                        "input_path",
                        JsonValue::String(styled.to_string_lossy().into_owned()),
                    ),
                    (
                        "output_path",
                        JsonValue::String(readback_path.to_string_lossy().into_owned()),
                    ),
                ]);
                let _ = adapter_one_shot(repo, adapter, &rb_req)?;
                let facts = json::parse(
                    &fs::read_to_string(&readback_path)
                        .map_err(|e| format!("missing readback.json: {e}"))?,
                )?;
                if facts
                    .get("exception")
                    .is_some_and(|e| !matches!(e, JsonValue::Null))
                {
                    return Err(format!(
                        "texture-readback exception: {}",
                        facts.to_compact_string()
                    ));
                }
                for flag in [
                    "ImageIO_decoded",
                    "texture_properties_present",
                    "semantic_properties_present",
                ] {
                    if !is_truthy(facts.get(flag)) {
                        return Err(format!(
                            "texture-readback missing {flag}: {}",
                            facts.to_compact_string()
                        ));
                    }
                }

                let people = tex
                    .get("people")
                    .and_then(JsonValue::as_array)
                    .ok_or("texture_metadata missing people array")?;
                let native_people_count = facts
                    .get("texture_person_count")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(-1);
                let native_readback_len = facts
                    .get("native_person_data_readback")
                    .and_then(JsonValue::as_array)
                    .map(|a| a.len())
                    .unwrap_or(usize::MAX);
                if native_people_count as usize != people.len()
                    || native_readback_len != people.len()
                {
                    return Err(format!(
                        "native person count mismatch: plist={}, count={}, readback={}",
                        people.len(),
                        native_people_count,
                        native_readback_len
                    ));
                }

                let mut ref_keys = BTreeSet::new();
                let mut native_groups = Vec::new();
                for person in people {
                    let key = person
                        .get("instance_mask_reference_key")
                        .and_then(JsonValue::as_str)
                        .ok_or("person missing instance_mask_reference_key")?;
                    if !ref_keys.insert(key.to_owned()) {
                        return Err(format!("duplicate instanceMaskReferenceKey: {key}"));
                    }
                    if person.get("mattify_non_empty") != Some(&JsonValue::Bool(true)) {
                        return Err("person missing Mattify stats".into());
                    }
                    for angle_key in ["face_pitch", "face_yaw", "face_roll"] {
                        let a = person
                            .get(angle_key)
                            .and_then(JsonValue::as_f64)
                            .unwrap_or(999.0);
                        if a.abs() > 360.0 {
                            return Err(format!("invalid {angle_key}={a}"));
                        }
                    }
                    if let Some(groups) = person
                        .get("image_stats_groups")
                        .and_then(JsonValue::as_array)
                    {
                        native_groups.push(JsonValue::Array(groups.to_vec()));
                    }
                }
                if !people.is_empty() {
                    let has_inst_aux = styled_graph
                        .get("aux_types")
                        .and_then(JsonValue::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|v| {
                                v.as_str()
                                    .is_some_and(|s| s.ends_with(":semanticpersoninstances"))
                            })
                        });
                    if !has_inst_aux {
                        return Err(
                            "person-bearing Texture HEIF missing :semanticpersoninstances auxC"
                                .into(),
                        );
                    }
                    // Also assert ImageIO MakerApple 84 + person/skin mattes on the person-bearing real Styles+Texture output!
                    let _ = check_imageio_maker_apple_84(repo, adapter, &styled)?;
                    let aux_req = obj([
                        ("schema_version", JsonValue::Int(i64::from(SCHEMA_VERSION))),
                        (
                            "operation",
                            JsonValue::String("imageio-auxiliary-facts".into()),
                        ),
                        (
                            "input_path",
                            JsonValue::String(styled.to_string_lossy().into_owned()),
                        ),
                    ]);
                    let aux = adapter_one_shot(repo, adapter, &aux_req)?;
                    for k in ["iso_gain_map", "portrait_effects_matte", "skin_matte"] {
                        if aux.get("auxiliary").and_then(|a| a.get(k))
                            != Some(&JsonValue::Bool(true))
                        {
                            return Err(format!(
                                "person Styles+Texture output missing ImageIO {k}"
                            ));
                        }
                    }
                }

                let rel_out = styled
                    .strip_prefix(out)
                    .unwrap_or(&styled)
                    .to_string_lossy()
                    .replace('\\', "/");
                let rel_fixture = fixture
                    .strip_prefix(repo)
                    .unwrap_or(fixture)
                    .to_string_lossy()
                    .replace('\\', "/");
                Ok(obj([
                    ("fixture", JsonValue::String(rel_fixture)),
                    ("output", JsonValue::String(rel_out)),
                    (
                        "bytes",
                        JsonValue::Int(
                            fs::metadata(&styled).map_err(|e| e.to_string())?.len() as i64
                        ),
                    ),
                    (
                        "sha256",
                        JsonValue::String(digest_file_hex(&styled).map_err(|e| e.to_string())?),
                    ),
                    ("people", JsonValue::Int(people.len() as i64)),
                    ("texture_version", JsonValue::Int(3)),
                    ("primary_and_gain_map_hevc_preserved", JsonValue::Bool(true)),
                    (
                        "decoded_dimensions",
                        JsonValue::Array(vec![
                            facts
                                .get("decoded_width")
                                .cloned()
                                .unwrap_or(JsonValue::Int(0)),
                            facts
                                .get("decoded_height")
                                .cloned()
                                .unwrap_or(JsonValue::Int(0)),
                        ]),
                    ),
                    ("native_groups", JsonValue::Array(native_groups)),
                ]))
            }));
        }
        let mut cases = Vec::with_capacity(handles.len());
        for h in handles {
            cases.push(
                h.join()
                    .map_err(|_| "texture worker panicked".to_owned())??,
            );
        }
        Ok(cases)
    });

    let mut summary_map = BTreeMap::new();
    summary_map.insert(
        "schema".into(),
        JsonValue::String("xdremux-product-texture-v1".into()),
    );
    summary_map.insert("head".into(), JsonValue::String(head));
    summary_map.insert(
        "build_configuration".into(),
        JsonValue::String(if release { "release" } else { "debug" }.into()),
    );
    summary_map.insert(
        "photos_device_result".into(),
        JsonValue::String(
            "new HDR product outputs require device import; earlier SDR research activation was user-reported".into(),
        ),
    );

    let final_res = match cases_res {
        Ok(cases) => {
            let has_person = cases
                .iter()
                .any(|c| c.get("people").and_then(JsonValue::as_i64).unwrap_or(0) > 0);
            let has_zero_person = cases
                .iter()
                .any(|c| c.get("people").and_then(JsonValue::as_i64).unwrap_or(-1) == 0);
            let mut tx_count = 0usize;
            if let Ok(entries) = fs::read_dir(&observations) {
                for entry in entries.flatten() {
                    if entry.path().join("final-native-readback.json").is_file() {
                        tx_count += 1;
                    }
                }
            }
            summary_map.insert(
                "native_transaction_count".into(),
                JsonValue::Int(tx_count as i64),
            );
            summary_map.insert("cases".into(), JsonValue::Array(cases.clone()));
            let ok = has_person && (all_fixtures || has_zero_person) && tx_count >= cases.len();
            summary_map.insert("passed".into(), JsonValue::Bool(ok));
            if !has_person {
                Err("Texture fixture run did not exercise measured person statistics".into())
            } else if !all_fixtures && !has_zero_person {
                Err("Texture fixture run did not verify zero-person non-fabrication".into())
            } else if tx_count < cases.len() {
                Err(format!(
                    "expected at least {} native texture transactions, observed {tx_count}",
                    cases.len()
                ))
            } else {
                Ok(())
            }
        }
        Err(e) => {
            summary_map.insert("cases".into(), JsonValue::Array(Vec::new()));
            summary_map.insert("passed".into(), JsonValue::Bool(false));
            Err(e)
        }
    };

    let summary_json = JsonValue::Object(summary_map).to_pretty_string();
    let _ = fs::write(out.join("result.json"), &summary_json);
    println!("{summary_json}");
    final_res
}

/// `apple-orientation`: generates the oriented gain-map HEIC (if missing) and
/// verifies real Apple `ImageIO` orientation readback via `read_oriented_heif_imageio.swift`.
pub fn run_apple_orientation() -> Result<(), String> {
    require_macos("apple-orientation")?;
    let repo = repository_root()?;
    let out_dir = env::var_os("XDREMUX_ORIENTATION_OUTPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("artifacts/product-integration/orientation"));
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let heic = out_dir.join("oriented-gain-map.heic");
    let expected = out_dir.join("expected.json");
    if !heic.is_file() || !expected.is_file() {
        let mut env_map = BTreeMap::new();
        env_map.insert(
            "XDREMUX_ORIENTATION_OUTPUT".into(),
            out_dir.to_string_lossy().into_owned(),
        );
        run_checked(
            "cargo",
            &[
                "test",
                "--locked",
                "-p",
                "xdremux-codec",
                "--test",
                "orientation_roundtrip",
                "rotated_gain_map_matches_primary_coded_orientation_after_libheif_transform",
                "--",
                "--exact",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(300)),
        )?;
    }
    let res = run_checked(
        "swift",
        &[
            "scripts/apple/read_oriented_heif_imageio.swift",
            heic.to_string_lossy().as_ref(),
            expected.to_string_lossy().as_ref(),
        ],
        &repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(120)),
    )?;
    fs::write(out_dir.join("imageio.json"), res.stdout.as_bytes()).map_err(|e| e.to_string())?;
    print!("{}", res.stdout);
    println!("PASS oriented HEIF ImageIO readback");
    Ok(())
}

/// Internal native Rust proxy for `apple-oppo-portrait`: logs operations and rejects any Vision call.
pub fn run_internal_vision_guard_proxy(extra_args: Vec<String>) -> ExitCode {
    let real_adapter = match env::var("XDREMUX_TEST_REAL_ADAPTER") {
        Ok(v) => v,
        Err(_) => {
            eprintln!("internal-vision-guard-proxy: missing XDREMUX_TEST_REAL_ADAPTER");
            return ExitCode::from(2);
        }
    };
    let trace_path = match env::var("XDREMUX_TEST_OPERATION_TRACE") {
        Ok(v) => PathBuf::from(v),
        Err(_) => {
            eprintln!("internal-vision-guard-proxy: missing XDREMUX_TEST_OPERATION_TRACE");
            return ExitCode::from(2);
        }
    };
    let mut child = match Command::new(&real_adapter)
        .args(&extra_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("vision-guard-proxy spawn error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut child_in = child.stdin.take().unwrap();
    let mut child_out = BufReader::new(child.stdout.take().unwrap());
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        if line.trim().is_empty() {
            continue;
        }
        let op = json::parse(&line)
            .ok()
            .and_then(|v| v.get("operation")?.as_str().map(str::to_owned))
            .unwrap_or_default();
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&trace_path)
        {
            let _ = writeln!(f, "{}", JsonValue::String(op.clone()).to_compact_string());
        }
        if op.to_ascii_lowercase().contains("vision") {
            eprintln!("OPPO-native path attempted Vision: {op}");
            let _ = child.kill();
            let _ = child.wait();
            return ExitCode::FAILURE;
        }
        if writeln!(child_in, "{line}").is_err() || child_in.flush().is_err() {
            break;
        }
        let mut resp = String::new();
        match child_out.read_line(&mut resp) {
            Ok(0) | Err(_) => {
                eprintln!("adapter closed without response");
                let _ = child.wait();
                return ExitCode::FAILURE;
            }
            Ok(_) => {
                if stdout.write_all(resp.as_bytes()).is_err() || stdout.flush().is_err() {
                    break;
                }
            }
        }
    }
    drop(child_in);
    let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    ExitCode::from(status as u8)
}

pub fn describe_texture_statistics_failure(request: &JsonValue) -> Option<String> {
    if request.get("operation").and_then(JsonValue::as_str) != Some("texture-statistics") {
        return None;
    }
    let mut details = BTreeMap::new();
    details.insert(
        "operation".into(),
        JsonValue::String("texture-statistics".into()),
    );
    if let Some(effect) = request
        .get("texture")
        .and_then(|t| t.get("effect"))
        .and_then(JsonValue::as_str)
    {
        details.insert("effect".into(), JsonValue::String(effect.to_owned()));
    }
    let report = request
        .get("output_path")
        .and_then(JsonValue::as_str)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|text| json::parse(&text).ok());
    if let Some(rep) = report.filter(|v| v.as_object().is_some()) {
        if let Some(stage) = rep.get("stage").and_then(JsonValue::as_str) {
            let truncated: String = stage.chars().take(80).collect();
            details.insert("stage".into(), JsonValue::String(truncated));
        }
        if let Some(exc) = rep.get("exception").and_then(JsonValue::as_object) {
            for (src_k, dst_k, limit) in
                [("name", "exception", 120usize), ("reason", "reason", 400)]
            {
                if let Some(val) = exc.get(src_k).and_then(JsonValue::as_str) {
                    let truncated: String = val.chars().take(limit).collect();
                    details.insert(dst_k.into(), JsonValue::String(truncated));
                }
            }
        }
    } else {
        details.insert("report".into(), JsonValue::String("unavailable".into()));
    }
    Some(format!(
        "Texture native failure {}",
        JsonValue::Object(details).to_compact_string()
    ))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_p = entry.path();
        let dst_p = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src_p, &dst_p)?;
        } else if entry.file_type()?.is_file() {
            fs::copy(&src_p, &dst_p)?;
        }
    }
    Ok(())
}

/// Internal native Rust proxy for `apple-texture`: transparently forwards persistent JSON-lines,
/// copies `carrier-production.json` staging trees while alive, and logs bounded diagnostics on EOF.
pub fn run_internal_texture_observer_proxy() -> ExitCode {
    let real_adapter = match env::var("XDREMUX_REAL_TEXTURE_ADAPTER") {
        Ok(v) => v,
        Err(_) => {
            eprintln!("internal-texture-observer-proxy: missing XDREMUX_REAL_TEXTURE_ADAPTER");
            return ExitCode::from(2);
        }
    };
    let evidence_dir = match env::var("XDREMUX_TEXTURE_OBSERVATIONS") {
        Ok(v) => PathBuf::from(v),
        Err(_) => {
            eprintln!("internal-texture-observer-proxy: missing XDREMUX_TEXTURE_OBSERVATIONS");
            return ExitCode::from(2);
        }
    };
    let mut child = match Command::new(&real_adapter)
        .arg("--persistent-json-lines")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("texture-observer-proxy spawn error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut child_in = child.stdin.take().unwrap();
    let mut child_out = BufReader::new(child.stdout.take().unwrap());
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req = json::parse(&line).unwrap_or(JsonValue::Null);
        let op = req
            .get("operation")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        if env::var("XDREMUX_TEXTURE_INJECT_FAILURE").ok().as_deref() == Some(op) {
            eprintln!("injected native statistics failure for publication regression");
            let _ = child.kill();
            let _ = child.wait();
            return ExitCode::from(73);
        }
        let wrote = writeln!(child_in, "{line}").is_ok() && child_in.flush().is_ok();
        let mut resp = String::new();
        let got = if wrote {
            child_out.read_line(&mut resp).unwrap_or(0)
        } else {
            0
        };
        if got == 0 {
            if let Some(diag) = describe_texture_statistics_failure(&req) {
                eprintln!("{diag}");
            }
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
            return ExitCode::from(code as u8);
        }
        if matches!(
            op,
            "texture-infer" | "texture-statistics" | "texture-readback"
        ) {
            let root_opt = match op {
                "texture-statistics" => req
                    .get("texture")
                    .and_then(|t| t.get("context_path"))
                    .and_then(JsonValue::as_str)
                    .map(PathBuf::from),
                "texture-infer" => req
                    .get("output_path")
                    .and_then(JsonValue::as_str)
                    .map(PathBuf::from),
                "texture-readback" => req
                    .get("output_path")
                    .and_then(JsonValue::as_str)
                    .and_then(|p| Path::new(p).parent().map(Path::to_path_buf)),
                _ => None,
            };
            if let Some(root) = root_opt {
                if root.join("carrier-production.json").is_file() {
                    if let Some(parent_name) = root.parent().and_then(|p| p.file_name()) {
                        let _ = copy_dir_recursive(&root, &evidence_dir.join(parent_name));
                    }
                }
            }
        }
        if stdout.write_all(resp.as_bytes()).is_err() || stdout.flush().is_err() {
            break;
        }
    }
    drop(child_in);
    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(0);
    ExitCode::from(code as u8)
}

fn load_fixture_sha256_manifest(repo: &Path) -> Result<BTreeMap<String, String>, String> {
    let text = fs::read_to_string(repo.join("fixtures/SHA256SUMS"))
        .map_err(|e| format!("cannot read fixtures/SHA256SUMS: {e}"))?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        if let (Some(sha), Some(rel)) = (parts.next(), parts.next()) {
            map.insert(rel.trim().to_owned(), sha.to_owned());
        }
    }
    Ok(map)
}

fn collect_heic_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            collect_heic_files(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("heic") {
            out.push(path);
        }
    }
    Ok(())
}

pub fn run_local_accept(base: &str, jobs: usize) -> Result<(), String> {
    require_macos("local-accept")?;
    let repo = repository_root()?;
    let plan = repo.join("scripts/ci/product-plan.json");
    let (passed, receipt) = crate::gate::run_gate(&repo, base, &plan, None, None, jobs, false)
        .map_err(|e| format!("{e:?}"))?;
    if !passed {
        return Err(format!(
            "product-plan gate failed (see {})",
            receipt.display()
        ));
    }
    if !crate::gate::verify_receipt_file(&repo, &receipt).map_err(|e| format!("{e:?}"))? {
        return Err("receipt verification failed".into());
    }
    run_apple_styles(None, None, None, true, false, true)?;
    println!("PASS local Apple Silicon end-to-end acceptance");
    Ok(())
}

pub fn cli_main(subcommand: &str, args: impl IntoIterator<Item = String>) -> ExitCode {
    let args_vec: Vec<String> = args.into_iter().collect();
    if subcommand == "internal-vision-guard-proxy" {
        return run_internal_vision_guard_proxy(args_vec);
    }
    if subcommand == "internal-texture-observer-proxy" {
        return run_internal_texture_observer_proxy();
    }

    let mut cli: Option<PathBuf> = None;
    let mut dev: Option<PathBuf> = None;
    let mut adapter: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut base = "origin/main".to_owned();
    let mut jobs = crate::process::default_jobs();
    let mut release = false;
    let mut skip_build = false;
    let mut all_fixtures = false;
    let mut require_semantic = false;

    let mut iter = args_vec.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--release" => release = true,
            "--skip-build" => skip_build = true,
            "--all-fixtures" => all_fixtures = true,
            "--require-semantic-candidates" => require_semantic = true,
            "--cli" | "--dev-cli" | "--adapter" | "--output" | "--base" | "--jobs" | "-j" => {
                let Some(val) = iter.next() else {
                    eprintln!("{subcommand}: {flag} requires a value");
                    return ExitCode::from(2);
                };
                match flag.as_str() {
                    "--cli" => cli = Some(PathBuf::from(val)),
                    "--dev-cli" => dev = Some(PathBuf::from(val)),
                    "--adapter" => adapter = Some(PathBuf::from(val)),
                    "--output" => output = Some(PathBuf::from(val)),
                    "--base" => base = val,
                    "--jobs" | "-j" => match crate::process::parse_jobs(&val) {
                        Ok(j) => jobs = j,
                        Err(e) => {
                            eprintln!("{subcommand}: {e}");
                            return ExitCode::from(2);
                        }
                    },
                    _ => unreachable!(),
                }
            }
            other => {
                eprintln!("{subcommand}: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }

    let result = match subcommand {
        "apple-handshake" => run_apple_handshake(adapter.as_deref(), release, skip_build),
        "apple-portrait" => run_apple_portrait(
            cli.as_deref(),
            dev.as_deref(),
            adapter.as_deref(),
            release,
            skip_build,
        ),
        "apple-oppo-portrait" => run_apple_oppo_portrait(
            cli.as_deref(),
            dev.as_deref(),
            adapter.as_deref(),
            release,
            skip_build,
        ),
        "apple-styles" => run_apple_styles(
            cli.as_deref(),
            dev.as_deref(),
            adapter.as_deref(),
            release,
            skip_build,
            require_semantic,
        ),
        "apple-texture" => run_apple_texture(
            cli.as_deref(),
            dev.as_deref(),
            adapter.as_deref(),
            output.as_deref(),
            release,
            skip_build,
            all_fixtures,
        ),
        "apple-orientation" => run_apple_orientation(),
        "local-accept" => run_local_accept(&base, jobs),
        other => Err(format!("unknown apple check '{other}'")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{subcommand} failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_statistics_eof_diagnostic_keeps_only_bounded_fields() {
        let dir = temp_dir("xdremux-texture-diag-test").unwrap();
        let report_path = dir.join("UnderEyeBrighten.json");
        let report_json = obj([
            ("stage", JsonValue::String("calculateStats".into())),
            (
                "exception",
                obj([
                    ("name", JsonValue::String("ExampleException".into())),
                    ("reason", JsonValue::String("shader unavailable".into())),
                ]),
            ),
            (
                "image_pixels",
                obj([("raw", JsonValue::String("internal pixel payload".into()))]),
            ),
            (
                "person_before_stats",
                obj([(
                    "geometry",
                    JsonValue::Array(vec![JsonValue::Int(1), JsonValue::Int(2)]),
                )]),
            ),
        ]);
        fs::write(&report_path, report_json.to_pretty_string()).unwrap();
        let req = obj([
            ("operation", JsonValue::String("texture-statistics".into())),
            (
                "output_path",
                JsonValue::String(report_path.to_string_lossy().into_owned()),
            ),
            (
                "texture",
                obj([("effect", JsonValue::String("UnderEyeBrighten".into()))]),
            ),
        ]);

        let line = describe_texture_statistics_failure(&req).expect("diagnostic emitted");
        let payload = line.strip_prefix("Texture native failure ").unwrap();
        let parsed = json::parse(payload).unwrap();
        assert_eq!(
            parsed.get("operation").and_then(JsonValue::as_str),
            Some("texture-statistics")
        );
        assert_eq!(
            parsed.get("effect").and_then(JsonValue::as_str),
            Some("UnderEyeBrighten")
        );
        assert_eq!(
            parsed.get("stage").and_then(JsonValue::as_str),
            Some("calculateStats")
        );
        assert_eq!(
            parsed.get("exception").and_then(JsonValue::as_str),
            Some("ExampleException")
        );
        assert_eq!(
            parsed.get("reason").and_then(JsonValue::as_str),
            Some("shader unavailable")
        );
        assert!(parsed.get("image_pixels").is_none());
        assert!(parsed.get("person_before_stats").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
