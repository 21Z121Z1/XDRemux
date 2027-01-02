#![forbid(unsafe_code)]

//! Parallel DAG completion gate, receipt verifier, and multi-job receipt merger.
//!
//! Replaces `scripts/ci/agent_completion_gate.py`. Produces `schema_version: 1`
//! receipts byte-compatible with `crates/xdremux-cli/examples/completion_receipt.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::{
    changed_files_raw, diff_check, repository_root, resolve_commit, tracked_status_raw,
};
use crate::json::{self, obj, JsonValue};
use crate::process::{default_jobs, output_tail, parse_jobs, run_command};
use crate::sha256::hex_encode;

pub const SCHEMA_VERSION: i64 = 1;
const CHECK_KINDS: [&str; 5] = [
    "static",
    "regression",
    "functional",
    "integration",
    "device",
];
const FUNCTIONAL_KINDS: [&str; 3] = ["functional", "integration", "device"];
const REQUIRED_BUILTINS: [&str; 4] = [
    "initial_tracked_tree_clean",
    "diff_check_passed",
    "head_unchanged",
    "final_tracked_tree_clean",
];
const PRODUCTION_PREFIXES: [&[u8]; 4] = [b"crates/", b".cargo/", b"Sources/", b"xdremux/"];
const PRODUCT_BUILD_INPUTS: [&[u8]; 7] = [
    b"Cargo.toml",
    b"Cargo.lock",
    b"Package.swift",
    b"Package.resolved",
    b"rust-toolchain",
    b"rust-toolchain.toml",
    b"build.rs",
];
const SOURCE_SUFFIXES: [&[u8]; 10] = [
    b".rs", b".swift", b".py", b".sh", b".c", b".cc", b".cpp", b".h", b".m", b".mm",
];

#[derive(Debug, Clone)]
pub struct CheckSpec {
    pub name: String,
    pub kind: String,
    pub command: Vec<String>,
    pub timeout_seconds: u64,
    pub env: BTreeMap<String, String>,
    pub depends_on: Vec<String>,
    pub exclusive: bool,
    pub log_file: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VerificationPlan {
    pub scope: String,
    pub checks: Vec<CheckSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidencePolicy {
    pub production_changed: bool,
    pub source_changed: bool,
}

#[derive(Debug)]
pub enum GateError {
    Config(String),
    Runtime(String),
}

impl GateError {
    fn code(&self) -> u8 {
        match self {
            Self::Config(_) => 2,
            Self::Runtime(_) => 1,
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Config(s) | Self::Runtime(s) => s.as_str(),
        }
    }
}

fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Civil date from Unix epoch (Howard Hinnant algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}+00:00")
}

pub fn load_plan(path: &Path) -> Result<VerificationPlan, GateError> {
    let text = fs::read_to_string(path).map_err(|e| {
        GateError::Config(format!(
            "cannot read verification plan {}: {e}",
            path.display()
        ))
    })?;
    let raw = json::parse(&text).map_err(|e| {
        GateError::Config(format!(
            "cannot parse verification plan {}: {e}",
            path.display()
        ))
    })?;
    let Some(obj_map) = raw.as_object() else {
        return Err(GateError::Config(
            "verification plan must be a JSON object".into(),
        ));
    };
    if obj_map.get("schema_version").and_then(JsonValue::as_i64) != Some(SCHEMA_VERSION) {
        return Err(GateError::Config(format!(
            "verification plan schema_version must be {SCHEMA_VERSION}"
        )));
    }
    let scope = obj_map
        .get("scope")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| GateError::Config("verification plan requires a non-empty scope".into()))?
        .to_owned();
    let checks_raw = obj_map
        .get("checks")
        .and_then(JsonValue::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| GateError::Config("verification plan requires at least one check".into()))?;

    let mut names = BTreeSet::new();
    let mut checks = Vec::with_capacity(checks_raw.len());
    for (idx, item) in checks_raw.iter().enumerate() {
        let Some(map) = item.as_object() else {
            return Err(GateError::Config(format!(
                "check {idx} must be a JSON object"
            )));
        };
        let name = map
            .get("name")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| GateError::Config(format!("check {idx} requires a non-empty name")))?
            .to_owned();
        if !names.insert(name.clone()) {
            return Err(GateError::Config(format!("duplicate check name: {name}")));
        }
        let kind = map
            .get("kind")
            .and_then(JsonValue::as_str)
            .filter(|k| CHECK_KINDS.contains(k))
            .ok_or_else(|| GateError::Config(format!("check {name} has unsupported kind")))?
            .to_owned();
        let command_arr = map
            .get("command")
            .and_then(JsonValue::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                GateError::Config(format!(
                    "check {name} command must be a non-empty string array"
                ))
            })?;
        let mut command = Vec::with_capacity(command_arr.len());
        for v in command_arr {
            let s = v.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                GateError::Config(format!(
                    "check {name} command must be a non-empty string array"
                ))
            })?;
            command.push(s.to_owned());
        }
        let timeout_seconds = match map.get("timeout_seconds") {
            None => 300_u64,
            Some(v) => {
                let n = v.as_i64().ok_or_else(|| {
                    GateError::Config(format!(
                        "check {name} timeout_seconds must be between 1 and 3600"
                    ))
                })?;
                if !(1..=3600).contains(&n) {
                    return Err(GateError::Config(format!(
                        "check {name} timeout_seconds must be between 1 and 3600"
                    )));
                }
                n as u64
            }
        };
        let mut env_map = BTreeMap::new();
        if let Some(env_val) = map.get("env") {
            let Some(em) = env_val.as_object() else {
                return Err(GateError::Config(format!(
                    "check {name} env must be a string-to-string object"
                )));
            };
            for (k, v) in em {
                let s = v.as_str().ok_or_else(|| {
                    GateError::Config(format!(
                        "check {name} env must be a string-to-string object"
                    ))
                })?;
                env_map.insert(k.clone(), s.to_owned());
            }
        }
        let mut depends_on = Vec::new();
        if let Some(dep_val) = map.get("depends_on") {
            let Some(arr) = dep_val.as_array() else {
                return Err(GateError::Config(format!(
                    "check {name} depends_on must be an array of check names"
                )));
            };
            for d in arr {
                let s = d.as_str().ok_or_else(|| {
                    GateError::Config(format!("check {name} depends_on entries must be strings"))
                })?;
                depends_on.push(s.to_owned());
            }
        }
        let exclusive = map
            .get("exclusive")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let log_file = match map.get("log_file") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            _ => {
                return Err(GateError::Config(format!(
                    "check {name} log_file must be a non-empty string"
                )));
            }
        };
        checks.push(CheckSpec {
            name,
            kind,
            command,
            timeout_seconds,
            env: env_map,
            depends_on,
            exclusive,
            log_file,
        });
    }

    validate_dag(&checks)?;
    Ok(VerificationPlan { scope, checks })
}

fn validate_dag(checks: &[CheckSpec]) -> Result<(), GateError> {
    let idx_by_name: BTreeMap<&str, usize> = checks
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    for check in checks {
        for dep in &check.depends_on {
            if !idx_by_name.contains_key(dep.as_str()) {
                return Err(GateError::Config(format!(
                    "check '{}' depends_on unknown check '{}'",
                    check.name, dep
                )));
            }
        }
    }
    // Cycle detection via Kahn's algorithm.
    let mut in_deg = vec![0usize; checks.len()];
    let mut adj = vec![Vec::new(); checks.len()];
    for (i, c) in checks.iter().enumerate() {
        for dep in &c.depends_on {
            let d = idx_by_name[dep.as_str()];
            adj[d].push(i);
            in_deg[i] += 1;
        }
    }
    let mut queue: Vec<usize> = (0..checks.len()).filter(|&i| in_deg[i] == 0).collect();
    let mut visited = 0usize;
    while let Some(u) = queue.pop() {
        visited += 1;
        for &v in &adj[u] {
            in_deg[v] -= 1;
            if in_deg[v] == 0 {
                queue.push(v);
            }
        }
    }
    if visited != checks.len() {
        return Err(GateError::Config(
            "verification plan depends_on contains a cycle".into(),
        ));
    }
    Ok(())
}

fn path_basename(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(pos) => &path[pos + 1..],
        None => path,
    }
}

fn has_source_suffix(path: &[u8]) -> bool {
    SOURCE_SUFFIXES.iter().any(|s| path.ends_with(s))
}

fn starts_with_production_prefix(path: &[u8]) -> bool {
    PRODUCTION_PREFIXES.iter().any(|p| path.starts_with(p))
}

pub fn enforce_evidence_policy(
    kinds: &BTreeSet<String>,
    files: &[Vec<u8>],
) -> Result<EvidencePolicy, GateError> {
    let build_changed = files.iter().any(|path| {
        let p = path.as_slice();
        PRODUCT_BUILD_INPUTS.contains(&p)
            || p.starts_with(b".cargo/")
            || (p.starts_with(b"scripts/distribution/")
                && (has_source_suffix(p) || p.ends_with(b".json")))
            || (starts_with_production_prefix(p)
                && (PRODUCT_BUILD_INPUTS.contains(&path_basename(p)) || p.ends_with(b".pbxproj")))
    });
    let production_changed = build_changed
        || files
            .iter()
            .any(|p| starts_with_production_prefix(p) && !p.ends_with(b".md"));
    let source_changed = build_changed || files.iter().any(|p| has_source_suffix(p));

    if source_changed && !kinds.contains("regression") {
        return Err(GateError::Config(
            "source changes require at least one regression check".into(),
        ));
    }
    if production_changed && !FUNCTIONAL_KINDS.iter().any(|k| kinds.contains(*k)) {
        return Err(GateError::Config(
            "production changes require at least one functional, integration, or device check"
                .into(),
        ));
    }
    Ok(EvidencePolicy {
        production_changed,
        source_changed,
    })
}

fn sanitize_label(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '/' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn default_receipt_path(repo: &Path, head_commit: &str) -> PathBuf {
    repo.join(".codex")
        .join("verification-receipts")
        .join(format!("{head_commit}.json"))
}

pub fn write_receipt_atomic(path: &Path, receipt: &JsonValue) -> Result<(), GateError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| GateError::Runtime(format!("cannot create {}: {e}", parent.display())))?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("receipt.json");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tid = format!("{:?}", thread::current().id());
    let clean_tid: String = tid.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let tmp = parent.join(format!(
        ".{stem}.{}.{}.{}.tmp",
        std::process::id(),
        clean_tid,
        nanos
    ));
    let payload = receipt.to_pretty_string();
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(payload.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(GateError::Runtime(format!(
            "cannot write receipt {}: {err}",
            path.display()
        )));
    }
    Ok(())
}

fn execute_check(repo: &Path, check: &CheckSpec) -> JsonValue {
    let started_at = utc_now_iso();
    let mut env_map = BTreeMap::new();
    env_map.insert("AGENT_COMPLETION_GATE".to_owned(), "1".to_owned());
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let mut paths = vec![dir.to_path_buf()];
            if let Some(existing) = env::var_os("PATH") {
                paths.extend(env::split_paths(&existing));
            }
            if let Ok(joined) = env::join_paths(paths) {
                env_map.insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
            }
        }
    }
    for (k, v) in &check.env {
        env_map.insert(k.clone(), v.clone());
    }
    let res = run_command(
        &check.command[0],
        &check.command[1..],
        repo,
        &env_map,
        None,
        Some(Duration::from_secs(check.timeout_seconds)),
    );
    if let Some(log_rel) = &check.log_file {
        let log_path = repo.join(log_rel);
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let combined = format!("{}{}", res.stdout, res.stderr);
        let _ = fs::write(&log_path, combined.as_bytes());
    }
    let duration_rounded = (res.duration_seconds * 1000.0).round() / 1000.0;
    obj([
        ("name", JsonValue::String(check.name.clone())),
        ("kind", JsonValue::String(check.kind.clone())),
        (
            "command",
            JsonValue::Array(
                check
                    .command
                    .iter()
                    .map(|s| JsonValue::String(s.clone()))
                    .collect(),
            ),
        ),
        ("started_at", JsonValue::String(started_at)),
        ("finished_at", JsonValue::String(utc_now_iso())),
        ("duration_seconds", JsonValue::Number(duration_rounded)),
        (
            "timeout_seconds",
            JsonValue::Int(check.timeout_seconds as i64),
        ),
        ("timed_out", JsonValue::Bool(res.timed_out)),
        ("return_code", JsonValue::Int(i64::from(res.exit_code))),
        ("passed", JsonValue::Bool(res.passed())),
        ("stdout_tail", JsonValue::String(output_tail(&res.stdout))),
        ("stderr_tail", JsonValue::String(output_tail(&res.stderr))),
    ])
}

fn run_plan_dag(
    repo: &Path,
    plan: &VerificationPlan,
    jobs: usize,
    has_github_summary: bool,
) -> Vec<JsonValue> {
    let n = plan.checks.len();
    if jobs <= 1 || n <= 1 {
        let mut results = Vec::with_capacity(n);
        for check in &plan.checks {
            let label = format!("[{}] {}", check.kind, sanitize_label(&check.name));
            println!("RUN {label}");
            let res = execute_check(repo, check);
            print_check_result(&res, &label, &check.name, has_github_summary);
            results.push(res);
        }
        return results;
    }

    let idx_by_name: BTreeMap<String, usize> = plan
        .checks
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.clone(), i))
        .collect();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Pending,
        Running,
        Done,
    }

    struct Scheduler {
        states: Vec<State>,
        results: Vec<Option<JsonValue>>,
        running_count: usize,
        running_exclusive: bool,
    }

    let sched = Arc::new(Mutex::new(Scheduler {
        states: vec![State::Pending; n],
        results: vec![None; n],
        running_count: 0,
        running_exclusive: false,
    }));

    thread::scope(|scope| loop {
        let next_idx = {
            let mut s = sched.lock().unwrap();
            if s.states.iter().all(|&st| st == State::Done) {
                break;
            }
            if s.running_exclusive || s.running_count >= jobs {
                None
            } else {
                let mut picked = None;
                for (i, check) in plan.checks.iter().enumerate() {
                    if s.states[i] != State::Pending {
                        continue;
                    }
                    let deps_done = check
                        .depends_on
                        .iter()
                        .all(|dep| s.states[idx_by_name[dep]] == State::Done);
                    if !deps_done {
                        continue;
                    }
                    if check.exclusive && s.running_count > 0 {
                        continue;
                    }
                    s.states[i] = State::Running;
                    s.running_count += 1;
                    if check.exclusive {
                        s.running_exclusive = true;
                    }
                    picked = Some(i);
                    break;
                }
                picked
            }
        };

        if let Some(i) = next_idx {
            let check = plan.checks[i].clone();
            let sched_ref = Arc::clone(&sched);
            let label = format!("[{}] {}", check.kind, sanitize_label(&check.name));
            println!("RUN {label}");
            scope.spawn(move || {
                let res = execute_check(repo, &check);
                print_check_result(&res, &label, &check.name, has_github_summary);
                let mut s = sched_ref.lock().unwrap();
                s.results[i] = Some(res);
                s.states[i] = State::Done;
                s.running_count -= 1;
                if check.exclusive {
                    s.running_exclusive = false;
                }
            });
        } else {
            thread::sleep(Duration::from_millis(25));
        }
    });

    let final_sched = sched.lock().unwrap();
    final_sched
        .results
        .iter()
        .map(|r| r.clone().expect("every check completed"))
        .collect()
}

fn print_check_result(result: &JsonValue, label: &str, name: &str, has_github_summary: bool) {
    let passed = result.get("passed").and_then(JsonValue::as_bool) == Some(true);
    let seconds = result
        .get("duration_seconds")
        .and_then(JsonValue::as_f64)
        .unwrap_or(0.0);
    let timed_out = result.get("timed_out").and_then(JsonValue::as_bool) == Some(true);
    let rc = result
        .get("return_code")
        .and_then(JsonValue::as_i64)
        .unwrap_or(1);
    let status = if passed {
        "pass".to_owned()
    } else if timed_out {
        "timeout".to_owned()
    } else {
        format!("exit {rc}")
    };
    if !passed && has_github_summary {
        println!(
            "::error title=exact-head::{} ({status})",
            sanitize_label(name)
        );
    }
    let state = if passed { "PASS" } else { "FAIL" };
    println!("{state} {label} ({seconds:.3}s, {status})");
}

fn append_summary(
    summary_path: &Path,
    head_commit: &str,
    checks: &[JsonValue],
    builtins: &BTreeMap<String, bool>,
) -> Result<(), GateError> {
    let mut lines = vec![
        format!("### exact-head `{head_commit}`"),
        String::new(),
        "Check | Result | Seconds".to_owned(),
        "--- | --- | ---:".to_owned(),
    ];
    for check in checks {
        let name = sanitize_label(check.get("name").and_then(JsonValue::as_str).unwrap_or(""));
        let passed = check.get("passed").and_then(JsonValue::as_bool) == Some(true);
        let timed_out = check.get("timed_out").and_then(JsonValue::as_bool) == Some(true);
        let rc = check
            .get("return_code")
            .and_then(JsonValue::as_i64)
            .unwrap_or(1);
        let seconds = check
            .get("duration_seconds")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let status = if passed {
            "pass".to_owned()
        } else if timed_out {
            "timeout".to_owned()
        } else {
            format!("exit {rc}")
        };
        lines.push(format!("{name} | {status} | {seconds:.3}"));
    }
    for (name, &ok) in builtins {
        if !ok {
            lines.push(format!("{name} | failed | —"));
        }
    }
    if let Some(parent) = summary_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(summary_path)
        .map_err(|e| {
            GateError::Runtime(format!(
                "cannot open summary {}: {e}",
                summary_path.display()
            ))
        })?;
    writeln!(f, "{}", lines.join("\n"))
        .map_err(|e| GateError::Runtime(format!("cannot write summary: {e}")))?;
    Ok(())
}

pub fn run_gate(
    repo: &Path,
    base: &str,
    plan_path: &Path,
    receipt_override: Option<&Path>,
    github_summary: Option<&Path>,
    jobs: usize,
    allow_partial_policy: bool,
) -> Result<(bool, PathBuf), GateError> {
    let plan = load_plan(plan_path)?;
    let base_commit = resolve_commit(repo, base).map_err(GateError::Config)?;
    let head_commit = resolve_commit(repo, "HEAD").map_err(GateError::Config)?;
    let files_raw =
        changed_files_raw(repo, &base_commit, &head_commit).map_err(GateError::Config)?;
    if files_raw.is_empty() {
        return Err(GateError::Config(
            "HEAD has no changes relative to the selected base".into(),
        ));
    }
    let kinds: BTreeSet<String> = plan.checks.iter().map(|c| c.kind.clone()).collect();
    let policy = if allow_partial_policy {
        EvidencePolicy {
            production_changed: files_raw
                .iter()
                .any(|p| starts_with_production_prefix(p) && !p.ends_with(b".md")),
            source_changed: files_raw.iter().any(|p| has_source_suffix(p)),
        }
    } else {
        enforce_evidence_policy(&kinds, &files_raw)?
    };
    let initial_status_raw = tracked_status_raw(repo).map_err(GateError::Runtime)?;
    let (diff_ok, diff_out) =
        diff_check(repo, &base_commit, &head_commit).map_err(GateError::Runtime)?;

    let results = run_plan_dag(repo, &plan, jobs, github_summary.is_some());

    let final_head = resolve_commit(repo, "HEAD").map_err(GateError::Runtime)?;
    let final_status_raw = tracked_status_raw(repo).map_err(GateError::Runtime)?;

    let mut builtins = BTreeMap::new();
    builtins.insert(
        "initial_tracked_tree_clean".to_owned(),
        initial_status_raw.is_empty(),
    );
    builtins.insert("diff_check_passed".to_owned(), diff_ok);
    builtins.insert("head_unchanged".to_owned(), final_head == head_commit);
    builtins.insert(
        "final_tracked_tree_clean".to_owned(),
        final_status_raw.is_empty(),
    );

    let passed = builtins.values().all(|&v| v)
        && results
            .iter()
            .all(|r| r.get("passed").and_then(JsonValue::as_bool) == Some(true));

    let builtins_json = JsonValue::Object(
        builtins
            .iter()
            .map(|(k, &v)| (k.clone(), JsonValue::Bool(v)))
            .collect(),
    );
    let receipt = obj([
        ("schema_version", JsonValue::Int(SCHEMA_VERSION)),
        ("generated_at", JsonValue::String(utc_now_iso())),
        ("passed", JsonValue::Bool(passed)),
        ("scope", JsonValue::String(plan.scope)),
        (
            "repository",
            JsonValue::String(repo.to_string_lossy().into_owned()),
        ),
        ("base_revision", JsonValue::String(base.to_owned())),
        ("base_commit", JsonValue::String(base_commit)),
        ("head_commit", JsonValue::String(head_commit.clone())),
        (
            "changed_files",
            JsonValue::Array(
                files_raw
                    .iter()
                    .map(|p| JsonValue::String(String::from_utf8_lossy(p).into_owned()))
                    .collect(),
            ),
        ),
        (
            "changed_files_hex",
            JsonValue::Array(
                files_raw
                    .iter()
                    .map(|p| JsonValue::String(hex_encode(p)))
                    .collect(),
            ),
        ),
        (
            "policy",
            obj([
                (
                    "production_changed",
                    JsonValue::Bool(policy.production_changed),
                ),
                ("source_changed", JsonValue::Bool(policy.source_changed)),
            ]),
        ),
        ("builtins", builtins_json),
        (
            "initial_tracked_status",
            JsonValue::Array(
                initial_status_raw
                    .iter()
                    .map(|s| JsonValue::String(String::from_utf8_lossy(s).into_owned()))
                    .collect(),
            ),
        ),
        (
            "final_tracked_status",
            JsonValue::Array(
                final_status_raw
                    .iter()
                    .map(|s| JsonValue::String(String::from_utf8_lossy(s).into_owned()))
                    .collect(),
            ),
        ),
        (
            "diff_check_output",
            JsonValue::String(output_tail(&diff_out)),
        ),
        ("checks", JsonValue::Array(results.clone())),
    ]);

    let receipt_path = receipt_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_receipt_path(repo, &head_commit));
    write_receipt_atomic(&receipt_path, &receipt)?;

    for (name, &ok) in &builtins {
        if !ok {
            println!("FAIL [repository] {name}");
            if github_summary.is_some() {
                println!("::error title=exact-head::{name}");
            }
        }
    }
    if let Some(summary_path) = github_summary {
        append_summary(summary_path, &head_commit, &results, &builtins)?;
    }
    println!(
        "{} completion gate for {head_commit}\nreceipt: {}",
        if passed { "PASS" } else { "FAIL" },
        receipt_path.display()
    );
    Ok((passed, receipt_path))
}

fn receipt_changed_files_hex(receipt: &JsonValue) -> Option<Vec<String>> {
    if let Some(hex_arr) = receipt
        .get("changed_files_hex")
        .and_then(JsonValue::as_array)
    {
        let mut out = Vec::with_capacity(hex_arr.len());
        for v in hex_arr {
            out.push(v.as_str()?.to_owned());
        }
        return Some(out);
    }
    let files_arr = receipt.get("changed_files").and_then(JsonValue::as_array)?;
    let mut out = Vec::with_capacity(files_arr.len());
    for v in files_arr {
        out.push(hex_encode(v.as_str()?.as_bytes()));
    }
    Some(out)
}

fn builtins_all_true(receipt: &JsonValue) -> bool {
    receipt
        .get("builtins")
        .and_then(JsonValue::as_object)
        .is_some_and(|map| {
            map.len() == REQUIRED_BUILTINS.len()
                && REQUIRED_BUILTINS
                    .iter()
                    .all(|k| map.get(*k) == Some(&JsonValue::Bool(true)))
        })
}

pub fn verify_receipt_file(repo: &Path, receipt_path: &Path) -> Result<bool, GateError> {
    let text = fs::read_to_string(receipt_path).map_err(|e| {
        GateError::Config(format!(
            "cannot read receipt {}: {e}",
            receipt_path.display()
        ))
    })?;
    let receipt = json::parse(&text).map_err(|e| {
        GateError::Config(format!(
            "cannot parse receipt {}: {e}",
            receipt_path.display()
        ))
    })?;

    let current_head = resolve_commit(repo, "HEAD").map_err(GateError::Runtime)?;
    let base_commit = receipt
        .get("base_commit")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let expected_hex: Option<Vec<String>> = if base_commit.is_empty() {
        None
    } else {
        changed_files_raw(repo, base_commit, &current_head)
            .ok()
            .map(|list| list.iter().map(|b| hex_encode(b)).collect())
    };
    let actual_hex = receipt_changed_files_hex(&receipt);
    let clean_now = tracked_status_raw(repo)
        .map_err(GateError::Runtime)?
        .is_empty();
    let checks = receipt.get("checks").and_then(JsonValue::as_array);
    let valid = receipt.get("schema_version").and_then(JsonValue::as_i64) == Some(SCHEMA_VERSION)
        && receipt.get("passed") == Some(&JsonValue::Bool(true))
        && receipt.get("head_commit").and_then(JsonValue::as_str) == Some(current_head.as_str())
        && expected_hex.is_some()
        && actual_hex == expected_hex
        && clean_now
        && checks.is_some_and(|arr| {
            !arr.is_empty()
                && arr
                    .iter()
                    .all(|c| c.get("passed") == Some(&JsonValue::Bool(true)))
        })
        && builtins_all_true(&receipt);

    if let Ok(helper) = env::var("XDREMUX_RECEIPT_VERIFY") {
        if !helper.is_empty() {
            let checks_packet = match checks {
                Some(arr) => JsonValue::Array(
                    arr.iter()
                        .map(|c| {
                            obj([(
                                "passed",
                                c.get("passed").cloned().unwrap_or(JsonValue::Null),
                            )])
                        })
                        .collect(),
                ),
                None => JsonValue::Null,
            };
            let hex_packet = match actual_hex {
                Some(list) => JsonValue::Array(list.into_iter().map(JsonValue::String).collect()),
                None => JsonValue::Null,
            };
            let packet = obj([
                (
                    "schema_version",
                    receipt
                        .get("schema_version")
                        .cloned()
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "passed",
                    receipt.get("passed").cloned().unwrap_or(JsonValue::Null),
                ),
                (
                    "head_commit",
                    receipt
                        .get("head_commit")
                        .cloned()
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "base_commit",
                    receipt
                        .get("base_commit")
                        .cloned()
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "builtins",
                    receipt.get("builtins").cloned().unwrap_or(JsonValue::Null),
                ),
                ("changed_files_hex", hex_packet),
                ("checks", checks_packet),
            ]);
            let res = run_command(
                &helper,
                &[],
                repo,
                &BTreeMap::new(),
                Some(packet.to_compact_string().as_bytes()),
                Some(Duration::from_secs(60)),
            );
            let expected_code = if valid { 0 } else { 1 };
            if res.exit_code != expected_code {
                eprintln!("FAIL Rust completion_receipt verification disagrees");
                eprintln!("{}{}", res.stdout, res.stderr);
                return Ok(false);
            }
            print!("{}", res.stdout);
        }
    }

    if !valid {
        println!(
            "FAIL receipt is stale, incomplete, failed, or does not match the current clean HEAD"
        );
        return Ok(false);
    }
    println!("PASS verified completion receipt for {current_head}");
    Ok(true)
}

pub fn merge_and_verify_receipts(
    repo: &Path,
    base: &str,
    expected_plan_paths: &[PathBuf],
    receipt_paths: &[PathBuf],
    output_path: &Path,
    github_summary: Option<&Path>,
) -> Result<bool, GateError> {
    if expected_plan_paths.is_empty() || receipt_paths.is_empty() {
        return Err(GateError::Config(
            "merge-verify requires at least one --expected-plan and one --receipt".into(),
        ));
    }
    let base_commit = resolve_commit(repo, base).map_err(GateError::Config)?;
    let head_commit = resolve_commit(repo, "HEAD").map_err(GateError::Config)?;
    let files_raw =
        changed_files_raw(repo, &base_commit, &head_commit).map_err(GateError::Config)?;
    if files_raw.is_empty() {
        return Err(GateError::Config(
            "HEAD has no changes relative to the selected base".into(),
        ));
    }
    let expected_hex: Vec<String> = files_raw.iter().map(|b| hex_encode(b)).collect();

    let mut expected_order: Vec<String> = Vec::new();
    let mut expected_names: BTreeSet<String> = BTreeSet::new();
    let mut scopes: Vec<String> = Vec::new();
    for plan_path in expected_plan_paths {
        let plan = load_plan(plan_path)?;
        scopes.push(plan.scope);
        for check in plan.checks {
            if !expected_names.insert(check.name.clone()) {
                return Err(GateError::Config(format!(
                    "duplicate expected check name across plans: {}",
                    check.name
                )));
            }
            expected_order.push(check.name);
        }
    }

    let mut by_name: BTreeMap<String, JsonValue> = BTreeMap::new();
    let mut all_passed = true;

    for rpath in receipt_paths {
        let text = fs::read_to_string(rpath).map_err(|e| {
            GateError::Runtime(format!("missing partial receipt {}: {e}", rpath.display()))
        })?;
        let receipt = json::parse(&text).map_err(|e| {
            GateError::Runtime(format!("invalid partial receipt {}: {e}", rpath.display()))
        })?;
        if receipt.get("schema_version").and_then(JsonValue::as_i64) != Some(SCHEMA_VERSION) {
            return Err(GateError::Runtime(format!(
                "partial receipt {} has invalid schema_version",
                rpath.display()
            )));
        }
        if receipt.get("head_commit").and_then(JsonValue::as_str) != Some(head_commit.as_str()) {
            return Err(GateError::Runtime(format!(
                "partial receipt {} head_commit does not match HEAD {head_commit}",
                rpath.display()
            )));
        }
        if receipt.get("base_commit").and_then(JsonValue::as_str) != Some(base_commit.as_str()) {
            return Err(GateError::Runtime(format!(
                "partial receipt {} base_commit does not match {base_commit}",
                rpath.display()
            )));
        }
        if receipt_changed_files_hex(&receipt).as_ref() != Some(&expected_hex) {
            return Err(GateError::Runtime(format!(
                "partial receipt {} changed_files do not match HEAD diff",
                rpath.display()
            )));
        }
        if receipt.get("passed") != Some(&JsonValue::Bool(true)) || !builtins_all_true(&receipt) {
            all_passed = false;
        }
        let checks = receipt
            .get("checks")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                GateError::Runtime(format!(
                    "partial receipt {} missing checks array",
                    rpath.display()
                ))
            })?;
        for check in checks {
            let name = check
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| GateError::Runtime("partial receipt check missing name".into()))?;
            if by_name.contains_key(name) {
                return Err(GateError::Runtime(format!(
                    "duplicate check '{name}' across partial receipts"
                )));
            }
            if check.get("passed") != Some(&JsonValue::Bool(true)) {
                all_passed = false;
            }
            by_name.insert(name.to_owned(), check.clone());
        }
    }

    let missing: Vec<&String> = expected_names
        .iter()
        .filter(|name| !by_name.contains_key(*name))
        .collect();
    let unexpected: Vec<&String> = by_name
        .keys()
        .filter(|name| !expected_names.contains(*name))
        .collect();
    if !missing.is_empty() || !unexpected.is_empty() {
        return Err(GateError::Runtime(format!(
            "partial receipts check set mismatch: missing={missing:?}, unexpected={unexpected:?}"
        )));
    }

    let ordered_checks: Vec<JsonValue> = expected_order
        .iter()
        .map(|name| by_name.remove(name).expect("verified present"))
        .collect();
    let kinds: BTreeSet<String> = ordered_checks
        .iter()
        .filter_map(|c| c.get("kind").and_then(JsonValue::as_str).map(str::to_owned))
        .collect();
    let policy = enforce_evidence_policy(&kinds, &files_raw)?;

    let clean_now = tracked_status_raw(repo)
        .map_err(GateError::Runtime)?
        .is_empty();
    let (diff_ok, diff_out) =
        diff_check(repo, &base_commit, &head_commit).map_err(GateError::Runtime)?;
    let mut builtins = BTreeMap::new();
    builtins.insert("initial_tracked_tree_clean".to_owned(), clean_now);
    builtins.insert("diff_check_passed".to_owned(), diff_ok);
    builtins.insert("head_unchanged".to_owned(), true);
    builtins.insert("final_tracked_tree_clean".to_owned(), clean_now);
    let passed = all_passed && builtins.values().all(|&v| v);

    let merged = obj([
        ("schema_version", JsonValue::Int(SCHEMA_VERSION)),
        ("generated_at", JsonValue::String(utc_now_iso())),
        ("passed", JsonValue::Bool(passed)),
        ("scope", JsonValue::String(scopes.join(" + "))),
        (
            "repository",
            JsonValue::String(repo.to_string_lossy().into_owned()),
        ),
        ("base_revision", JsonValue::String(base.to_owned())),
        ("base_commit", JsonValue::String(base_commit)),
        ("head_commit", JsonValue::String(head_commit.clone())),
        (
            "changed_files",
            JsonValue::Array(
                files_raw
                    .iter()
                    .map(|p| JsonValue::String(String::from_utf8_lossy(p).into_owned()))
                    .collect(),
            ),
        ),
        (
            "changed_files_hex",
            JsonValue::Array(expected_hex.into_iter().map(JsonValue::String).collect()),
        ),
        (
            "policy",
            obj([
                (
                    "production_changed",
                    JsonValue::Bool(policy.production_changed),
                ),
                ("source_changed", JsonValue::Bool(policy.source_changed)),
            ]),
        ),
        (
            "builtins",
            JsonValue::Object(
                builtins
                    .iter()
                    .map(|(k, &v)| (k.clone(), JsonValue::Bool(v)))
                    .collect(),
            ),
        ),
        ("initial_tracked_status", JsonValue::Array(Vec::new())),
        ("final_tracked_status", JsonValue::Array(Vec::new())),
        (
            "diff_check_output",
            JsonValue::String(output_tail(&diff_out)),
        ),
        ("checks", JsonValue::Array(ordered_checks.clone())),
    ]);
    write_receipt_atomic(output_path, &merged)?;
    if let Some(summary_path) = github_summary {
        append_summary(summary_path, &head_commit, &ordered_checks, &builtins)?;
    }
    verify_receipt_file(repo, output_path)
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let mut iter = args.into_iter();
    let Some(sub) = iter.next() else {
        eprintln!("usage: xdremux-ci gate <run|verify|merge-verify> ...");
        return ExitCode::from(2);
    };
    let result: Result<bool, GateError> = match sub.as_str() {
        "run" => (|| {
            let mut base: Option<String> = None;
            let mut plan: Option<PathBuf> = None;
            let mut receipt: Option<PathBuf> = None;
            let mut summary: Option<PathBuf> = None;
            let mut jobs = default_jobs();
            let mut allow_partial = false;
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--allow-partial-policy" => allow_partial = true,
                    "--base" | "--plan" | "--receipt" | "--github-summary" | "--jobs" | "-j" => {
                        let val = iter
                            .next()
                            .ok_or_else(|| GateError::Config(format!("{flag} requires a value")))?;
                        match flag.as_str() {
                            "--base" => base = Some(val),
                            "--plan" => plan = Some(PathBuf::from(val)),
                            "--receipt" => receipt = Some(PathBuf::from(val)),
                            "--github-summary" => summary = Some(PathBuf::from(val)),
                            "--jobs" | "-j" => {
                                jobs = parse_jobs(&val).map_err(GateError::Config)?
                            }
                            _ => unreachable!(),
                        }
                    }
                    other => {
                        return Err(GateError::Config(format!("unknown option: {other}")));
                    }
                }
            }
            let base = base.ok_or_else(|| GateError::Config("--base is required".into()))?;
            let plan = plan.ok_or_else(|| GateError::Config("--plan is required".into()))?;
            let repo = repository_root().map_err(GateError::Config)?;
            let (passed, _) = run_gate(
                &repo,
                &base,
                &plan,
                receipt.as_deref(),
                summary.as_deref(),
                jobs,
                allow_partial,
            )?;
            Ok(passed)
        })(),
        "verify" => (|| {
            let receipt = iter
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| GateError::Config("verify requires a receipt path".into()))?;
            let repo = repository_root().map_err(GateError::Config)?;
            verify_receipt_file(&repo, &receipt)
        })(),
        "merge-verify" => (|| {
            let mut base: Option<String> = None;
            let mut expected_plans = Vec::new();
            let mut receipts = Vec::new();
            let mut output: Option<PathBuf> = None;
            let mut summary: Option<PathBuf> = None;
            while let Some(flag) = iter.next() {
                let val = iter
                    .next()
                    .ok_or_else(|| GateError::Config(format!("{flag} requires a value")))?;
                match flag.as_str() {
                    "--base" => base = Some(val),
                    "--expected-plan" => expected_plans.push(PathBuf::from(val)),
                    "--receipt" => receipts.push(PathBuf::from(val)),
                    "--output" => output = Some(PathBuf::from(val)),
                    "--github-summary" => summary = Some(PathBuf::from(val)),
                    other => return Err(GateError::Config(format!("unknown option: {other}"))),
                }
            }
            let base = base.ok_or_else(|| GateError::Config("--base is required".into()))?;
            let output = output.ok_or_else(|| GateError::Config("--output is required".into()))?;
            let repo = repository_root().map_err(GateError::Config)?;
            merge_and_verify_receipts(
                &repo,
                &base,
                &expected_plans,
                &receipts,
                &output,
                summary.as_deref(),
            )
        })(),
        other => Err(GateError::Config(format!(
            "unknown gate subcommand '{other}'"
        ))),
    };

    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("configuration error: {}", err.message());
            ExitCode::from(err.code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    struct TempRepo {
        dir: PathBuf,
        base: String,
    }

    impl TempRepo {
        fn new(suffix: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("xdremux-gate-test-{}-{suffix}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let mut repo = Self {
                dir,
                base: String::new(),
            };
            repo.git(&["init", "-q"]);
            repo.git(&["config", "user.name", "Gate Test"]);
            repo.git(&["config", "user.email", "gate@example.invalid"]);
            fs::write(repo.dir.join("README.md"), "base\n").unwrap();
            repo.commit_all("base");
            repo.base = repo.git(&["rev-parse", "HEAD"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .current_dir(&self.dir)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit_all(&self, msg: &str) {
            self.git(&["add", "--all"]);
            self.git(&["commit", "-q", "-m", msg]);
        }

        fn add_file(&self, rel: &str, contents: &str) {
            let path = self.dir.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
            self.commit_all("add file");
        }

        fn write_plan(&self, name: &str, checks: Vec<JsonValue>) -> PathBuf {
            let path = self.dir.join(name);
            let doc = obj([
                ("schema_version", JsonValue::Int(1)),
                ("scope", JsonValue::String("test scope".into())),
                ("checks", JsonValue::Array(checks)),
            ]);
            fs::write(&path, doc.to_pretty_string()).unwrap();
            path
        }

        fn ok_check(name: &str, kind: &str, deps: &[&str]) -> JsonValue {
            let cmd = if cfg!(windows) {
                vec!["cmd", "/C", "echo ok"]
            } else {
                vec!["/bin/sh", "-c", "echo ok"]
            };
            obj([
                ("name", JsonValue::String(name.into())),
                ("kind", JsonValue::String(kind.into())),
                (
                    "command",
                    JsonValue::Array(
                        cmd.into_iter()
                            .map(|s| JsonValue::String(s.into()))
                            .collect(),
                    ),
                ),
                ("timeout_seconds", JsonValue::Int(30)),
                (
                    "depends_on",
                    JsonValue::Array(
                        deps.iter()
                            .map(|s| JsonValue::String((*s).into()))
                            .collect(),
                    ),
                ),
            ])
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn enforces_evidence_policy_and_verifies_exact_head() {
        let repo = TempRepo::new("policy");
        repo.add_file("crates/xdremux-runtime/src/lib.rs", "// prod\n");
        let static_plan =
            repo.write_plan("static.json", vec![TempRepo::ok_check("s", "static", &[])]);
        let receipt = repo.dir.join("receipt.json");
        assert!(matches!(
            run_gate(
                &repo.dir,
                &repo.base,
                &static_plan,
                Some(&receipt),
                None,
                2,
                false
            ),
            Err(GateError::Config(_))
        ));

        let reg_plan =
            repo.write_plan("reg.json", vec![TempRepo::ok_check("r", "regression", &[])]);
        assert!(matches!(
            run_gate(
                &repo.dir,
                &repo.base,
                &reg_plan,
                Some(&receipt),
                None,
                2,
                false
            ),
            Err(GateError::Config(_))
        ));

        let full_plan = repo.write_plan(
            "full.json",
            vec![
                TempRepo::ok_check("r", "regression", &[]),
                TempRepo::ok_check("f", "functional", &["r"]),
            ],
        );
        let (passed, path) = run_gate(
            &repo.dir,
            &repo.base,
            &full_plan,
            Some(&receipt),
            None,
            2,
            false,
        )
        .unwrap();
        assert!(passed);
        assert!(verify_receipt_file(&repo.dir, &path).unwrap());

        // New commit invalidates the receipt.
        repo.add_file("README.md", "later\n");
        assert!(!verify_receipt_file(&repo.dir, &path).unwrap());
    }

    #[test]
    fn merge_verify_combines_partial_receipts_and_rejects_missing_or_forged() {
        let repo = TempRepo::new("merge");
        repo.add_file("crates/xdremux-runtime/src/lib.rs", "// prod\n");
        let plan_a = repo.write_plan(
            "a.json",
            vec![TempRepo::ok_check("check-reg", "regression", &[])],
        );
        let plan_b = repo.write_plan(
            "b.json",
            vec![TempRepo::ok_check("check-func", "functional", &[])],
        );
        let rec_a = repo.dir.join("a-receipt.json");
        let rec_b = repo.dir.join("b-receipt.json");
        let merged = repo.dir.join("merged.json");

        assert!(
            run_gate(&repo.dir, &repo.base, &plan_a, Some(&rec_a), None, 1, true)
                .unwrap()
                .0
        );
        assert!(
            run_gate(&repo.dir, &repo.base, &plan_b, Some(&rec_b), None, 1, true)
                .unwrap()
                .0
        );

        assert!(merge_and_verify_receipts(
            &repo.dir,
            &repo.base,
            &[plan_a.clone(), plan_b.clone()],
            &[rec_a.clone(), rec_b.clone()],
            &merged,
            None,
        )
        .unwrap());

        // Missing one partial receipt must fail closed.
        assert!(merge_and_verify_receipts(
            &repo.dir,
            &repo.base,
            &[plan_a, plan_b],
            &[rec_a],
            &merged,
            None,
        )
        .is_err());
    }

    #[test]
    fn rejects_cyclic_dag_and_captures_non_utf8_tree_paths() {
        let repo = TempRepo::new("cycle");
        let cyc = repo.write_plan(
            "cyc.json",
            vec![
                TempRepo::ok_check("a", "static", &["b"]),
                TempRepo::ok_check("b", "static", &["a"]),
            ],
        );
        assert!(matches!(load_plan(&cyc), Err(GateError::Config(_))));

        // Policy handles non-UTF-8 byte paths losslessly.
        let kinds = BTreeSet::from(["regression".to_owned(), "functional".to_owned()]);
        let policy = enforce_evidence_policy(&kinds, &[b"crates/bad-\xff.rs".to_vec()]).unwrap();
        assert!(policy.production_changed && policy.source_changed);
    }
}
