#![forbid(unsafe_code)]

//! Native parallel & balanced-sharded Cargo test scheduler (`xdremux-ci test-runner`).
//!
//! Replaces both external `cargo-nextest` downloads and serial `cargo test --workspace`.
//! 1. Builds test binaries once via `cargo test --locked --no-run --message-format=json`.
//! 2. Enumerates tests across all compiled test binaries in parallel via `--list --format terse`.
//! 3. Splits heavy integration suites into individual per-test work items and distributes
//!    work evenly across `--shard i/N` (round-robin over sorted heavy items + sorted fast binaries)
//!    so no single slow integration binary stalls a runner.
//! 4. Executes all work items concurrently with `Stdio::null()` stdin (preventing PTY hangs)
//!    and reports the slowest items plus exact pass/fail counts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::git::repository_root;
use crate::json::{self, JsonValue};
use crate::process::{default_jobs, output_tail, parse_jobs, run_command};

/// Integration test targets known to contain multi-second media conversions.
/// Splitting these into per-test work items ensures balanced parallel & sharded scheduling.
const HEAVY_BINARIES: [&str; 21] = [
    "live_photo_batch",
    "live_photo_pvt",
    "live_photo_fixture",
    "live_photo_jpeg_fixtures",
    "live_photo_negative",
    "unified_target",
    "portable_apple_contracts",
    "portable_source",
    "real_p3_sources",
    "hdr_metadata_wiring",
    "iso_jpeg_metadata",
    "jpeg_registered",
    "cinematic_envelope",
    "batch",
    "batch_android_motion_photo",
    "batch_resume",
    "android_motion_photo",
    "hdr_profile",
    "jpeg_validation",
    "iso_heif_source",
    "xdremux_runtime",
];

/// Targets & test-name prefixes that only compile/run on macOS (`#[cfg(target_os = "macos")]`).
const MACOS_ONLY_TARGETS: [&str; 6] = [
    "apple_adapter",
    "apple_portrait_rend",
    "native_gtc_consumer",
    "native_thumbnail_decode",
    "system_heif_hdr",
    "cinematic_envelope",
];

const MACOS_ONLY_TEST_PREFIXES: [&str; 6] = [
    "apple_adapter::",
    "apple_live_styles::",
    "apple_styles::tests::",
    "apple_texture::",
    "cinematic_camera::",
    "style_reconstruction::",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TestBinary {
    pub package: String,
    pub target: String,
    pub manifest_dir: PathBuf,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkItem {
    pub id: String,
    pub manifest_dir: PathBuf,
    pub executable: PathBuf,
    pub exact_test: Option<String>,
    pub expected_count: usize,
    pub heavy: bool,
}

#[derive(Debug, Clone)]
pub struct TestRunnerConfig {
    pub shard_index: usize, // 1-based
    pub shard_total: usize,
    pub jobs: usize,
    pub include_doctests: bool,
    pub macos_only: bool,
    pub packages: Vec<String>,
    pub list_only: bool,
    pub log_path: Option<PathBuf>,
}

pub fn parse_shard(raw: &str) -> Result<(usize, usize), String> {
    let (a, b) = raw
        .split_once('/')
        .ok_or_else(|| format!("invalid --shard '{raw}' (expected i/N, e.g. 1/3)"))?;
    let idx: usize = a
        .parse()
        .map_err(|_| format!("invalid shard index '{a}'"))?;
    let total: usize = b
        .parse()
        .map_err(|_| format!("invalid shard count '{b}'"))?;
    if total == 0 || idx == 0 || idx > total {
        return Err(format!(
            "shard {idx}/{total} out of range (require 1 <= i <= N)"
        ));
    }
    Ok((idx, total))
}

fn build_test_binaries(
    repo: &Path,
    packages: &[String],
    macos_only: bool,
) -> Result<Vec<TestBinary>, String> {
    let mut args: Vec<String> = vec![
        "test".into(),
        "--locked".into(),
        "--no-run".into(),
        "--message-format=json".into(),
    ];
    if packages.is_empty() {
        if macos_only {
            // Compile only genuinely macOS-gated test targets plus orientation_roundtrip
            // (reused immediately by `apple-orientation`) instead of all 40+ portable targets.
            args.extend([
                "-p".into(),
                "xdremux-runtime".into(),
                "--lib".into(),
                "--test".into(),
                "apple_adapter".into(),
                "--test".into(),
                "apple_portrait_rend".into(),
                "--test".into(),
                "cinematic_envelope".into(),
                "--test".into(),
                "native_gtc_consumer".into(),
                "--test".into(),
                "native_thumbnail_decode".into(),
                "--test".into(),
                "system_heif_hdr".into(),
                "-p".into(),
                "xdremux-cli".into(),
                "--test".into(),
                "dng_styles".into(),
                "--test".into(),
                "cinematic_envelope".into(),
                "-p".into(),
                "xdremux-codec".into(),
                "--test".into(),
                "orientation_roundtrip".into(),
            ]);
        } else {
            // Match `cargo test --workspace` (--lib --bins --tests; examples run in their owning gates).
            args.extend([
                "--workspace".into(),
                "--lib".into(),
                "--bins".into(),
                "--tests".into(),
            ]);
        }
    } else {
        for pkg in packages {
            args.push("-p".into());
            args.push(pkg.clone());
        }
        args.extend(["--lib".into(), "--bins".into(), "--tests".into()]);
    }

    let res = run_command(
        "cargo",
        &args,
        repo,
        &BTreeMap::new(),
        None,
        Some(Duration::from_secs(1800)),
    );
    if !res.passed() {
        return Err(format!(
            "cargo test --no-run failed (exit={}):\n{}",
            res.exit_code,
            output_tail(&res.stderr)
        ));
    }

    let mut seen = BTreeSet::new();
    let mut binaries = Vec::new();
    for line in res.stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = json::parse(trimmed) else {
            continue;
        };
        if val.get("reason").and_then(JsonValue::as_str) != Some("compiler-artifact") {
            continue;
        }
        let is_test = val
            .get("profile")
            .and_then(|p| p.get("test"))
            .and_then(JsonValue::as_bool)
            == Some(true);
        if !is_test {
            continue;
        }
        let Some(exe_str) = val.get("executable").and_then(JsonValue::as_str) else {
            continue;
        };
        let exe = PathBuf::from(exe_str);
        if !seen.insert(exe.clone()) {
            continue;
        }
        let target = val
            .get("target")
            .and_then(|t| t.get("name"))
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let pkg_id = val
            .get("package_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let package = pkg_id
            .rsplit('/')
            .next()
            .unwrap_or(pkg_id)
            .split(['#', '@', ' '])
            .next()
            .unwrap_or("unknown")
            .to_owned();
        let manifest_dir = val
            .get("manifest_path")
            .and_then(JsonValue::as_str)
            .and_then(|p| Path::new(p).parent().map(Path::to_path_buf))
            .unwrap_or_else(|| repo.to_path_buf());
        binaries.push(TestBinary {
            package,
            target,
            manifest_dir,
            executable: exe,
        });
    }
    binaries.sort();
    Ok(binaries)
}

fn parse_terse_test_list(stdout: &str) -> Vec<String> {
    let mut tests = Vec::new();
    for line in stdout.lines() {
        if let Some(name) = line.strip_suffix(": test") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                tests.push(trimmed.to_owned());
            }
        }
    }
    tests.sort();
    tests
}

fn is_macos_only_test(bin: &TestBinary, test_name: &str) -> bool {
    if MACOS_ONLY_TARGETS.contains(&bin.target.as_str()) {
        return true;
    }
    if bin.package == "xdremux-runtime"
        && MACOS_ONLY_TEST_PREFIXES
            .iter()
            .any(|p| test_name.starts_with(p))
    {
        return true;
    }
    if bin.package == "xdremux-cli"
        && matches!(bin.target.as_str(), "dng_styles" | "cinematic_envelope")
    {
        return true;
    }
    false
}

pub fn build_work_items(
    discovered: &[(TestBinary, Vec<String>)],
    macos_only: bool,
) -> Vec<WorkItem> {
    let mut heavy_items = Vec::new();
    let mut fast_items = Vec::new();

    for (bin, all_tests) in discovered {
        let filtered: Vec<&String> = if macos_only {
            all_tests
                .iter()
                .filter(|name| is_macos_only_test(bin, name))
                .collect()
        } else {
            all_tests.iter().collect()
        };
        if filtered.is_empty() {
            continue;
        }
        let is_heavy = HEAVY_BINARIES.contains(&bin.target.as_str());
        if is_heavy || macos_only {
            for name in filtered {
                heavy_items.push(WorkItem {
                    id: format!("{}::{}::{}", bin.package, bin.target, name),
                    manifest_dir: bin.manifest_dir.clone(),
                    executable: bin.executable.clone(),
                    exact_test: Some(name.clone()),
                    expected_count: 1,
                    heavy: is_heavy,
                });
            }
        } else {
            fast_items.push(WorkItem {
                id: format!("{}::{}", bin.package, bin.target),
                manifest_dir: bin.manifest_dir.clone(),
                executable: bin.executable.clone(),
                exact_test: None,
                expected_count: filtered.len(),
                heavy: false,
            });
        }
    }

    heavy_items.sort();
    fast_items.sort();
    heavy_items.extend(fast_items);
    heavy_items
}

pub fn select_shard(items: &[WorkItem], shard_index: usize, shard_total: usize) -> Vec<WorkItem> {
    if shard_total <= 1 {
        return items.to_vec();
    }
    let mut heavy: Vec<&WorkItem> = items.iter().filter(|w| w.heavy).collect();
    let mut fast: Vec<&WorkItem> = items.iter().filter(|w| !w.heavy).collect();
    heavy.sort();
    fast.sort();
    let target = shard_index - 1;
    let mut selected = Vec::new();
    for (i, item) in heavy.into_iter().enumerate() {
        if i % shard_total == target {
            selected.push(item.clone());
        }
    }
    for (i, item) in fast.into_iter().enumerate() {
        if i % shard_total == target {
            selected.push(item.clone());
        }
    }
    selected
}

type DiscoveredSlot = Mutex<Option<Result<(TestBinary, Vec<String>), String>>>;

fn discover_tests(
    repo: &Path,
    binaries: &[TestBinary],
    jobs: usize,
) -> Result<Vec<(TestBinary, Vec<String>)>, String> {
    let workers = jobs.min(binaries.len().max(1));
    let next = AtomicUsize::new(0);
    let results: Vec<DiscoveredSlot> = (0..binaries.len()).map(|_| Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..workers {
            let next = &next;
            let results = &results;
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= binaries.len() {
                    break;
                }
                let bin = &binaries[idx];
                let res = run_command(
                    bin.executable.to_string_lossy().as_ref(),
                    &["--list".into(), "--format".into(), "terse".into()],
                    repo,
                    &BTreeMap::new(),
                    None,
                    Some(Duration::from_secs(60)),
                );
                let entry = if res.passed() {
                    Ok((bin.clone(), parse_terse_test_list(&res.stdout)))
                } else {
                    Err(format!(
                        "failed to list tests in {}::{}: {}",
                        bin.package,
                        bin.target,
                        output_tail(&res.stderr)
                    ))
                };
                *results[idx].lock().unwrap() = Some(entry);
            });
        }
    });

    let mut out = Vec::with_capacity(binaries.len());
    for slot in results {
        out.push(slot.into_inner().unwrap().expect("discovered")?);
    }
    Ok(out)
}

pub fn run(cfg: &TestRunnerConfig) -> Result<(), String> {
    let started = Instant::now();
    let repo = repository_root()?;
    let binaries = build_test_binaries(&repo, &cfg.packages, cfg.macos_only)?;
    let discovered = discover_tests(&repo, &binaries, cfg.jobs)?;
    let all_items = build_work_items(&discovered, cfg.macos_only);
    let selected = select_shard(&all_items, cfg.shard_index, cfg.shard_total);

    if cfg.list_only {
        for item in &selected {
            println!("{} ({})", item.id, item.expected_count);
        }
        return Ok(());
    }

    let total_tests: usize = selected.iter().map(|w| w.expected_count).sum();
    let mut log_buf = String::new();
    let header = format!(
        "xdremux-ci test-runner: shard {}/{}, jobs={}, items={}, tests={} (compiled in {:.2}s)",
        cfg.shard_index,
        cfg.shard_total,
        cfg.jobs,
        selected.len(),
        total_tests,
        started.elapsed().as_secs_f64()
    );
    println!("{header}");
    log_buf.push_str(&header);
    log_buf.push('\n');

    struct ItemOutcome {
        id: String,
        passed: bool,
        seconds: f64,
        detail: String,
    }

    let next = AtomicUsize::new(0);
    let outcomes: Mutex<Vec<ItemOutcome>> = Mutex::new(Vec::with_capacity(selected.len()));
    let workers = cfg.jobs.min(selected.len().max(1));

    thread::scope(|scope| {
        for _ in 0..workers {
            let next = &next;
            let selected = &selected;
            let outcomes = &outcomes;
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= selected.len() {
                    break;
                }
                let item = &selected[idx];
                let args: Vec<String> = match &item.exact_test {
                    Some(name) => vec!["--exact".into(), name.clone(), "--nocapture".into()],
                    None => vec!["--test-threads=2".into()],
                };
                let mut env_map = BTreeMap::new();
                env_map.insert(
                    "CARGO_MANIFEST_DIR".into(),
                    item.manifest_dir.to_string_lossy().into_owned(),
                );
                let res = run_command(
                    item.executable.to_string_lossy().as_ref(),
                    &args,
                    &item.manifest_dir,
                    &env_map,
                    None,
                    Some(Duration::from_secs(600)),
                );
                let detail = if res.passed() {
                    String::new()
                } else {
                    format!(
                        "exit={} timed_out={}\nstdout:\n{}\nstderr:\n{}",
                        res.exit_code,
                        res.timed_out,
                        output_tail(&res.stdout),
                        output_tail(&res.stderr)
                    )
                };
                outcomes.lock().unwrap().push(ItemOutcome {
                    id: item.id.clone(),
                    passed: res.passed(),
                    seconds: res.duration_seconds,
                    detail,
                });
            });
        }
    });

    let mut finished = outcomes.into_inner().unwrap();
    finished.sort_by(|a, b| {
        b.seconds
            .partial_cmp(&a.seconds)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut failures = Vec::new();
    for o in &finished {
        if !o.passed {
            failures.push(o);
        }
    }

    let mut summary_lines = Vec::new();
    summary_lines.push("Slowest test work items:".to_owned());
    for o in finished.iter().take(10) {
        summary_lines.push(format!(
            "  {:7.2}s  {}  {}",
            o.seconds,
            if o.passed { "PASS" } else { "FAIL" },
            o.id
        ));
    }
    for line in &summary_lines {
        println!("{line}");
        log_buf.push_str(line);
        log_buf.push('\n');
    }

    if !failures.is_empty() {
        for f in &failures {
            let msg = format!("FAIL {} ({:.2}s):\n{}", f.id, f.seconds, f.detail);
            eprintln!("{msg}");
            log_buf.push_str(&msg);
            log_buf.push('\n');
        }
        if let Some(log) = &cfg.log_path {
            if let Some(parent) = log.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(log, &log_buf);
        }
        return Err(format!("{} test work item(s) failed", failures.len()));
    }

    if cfg.include_doctests {
        let doc_started = Instant::now();
        let mut doc_args: Vec<String> = vec!["test".into(), "--locked".into(), "--doc".into()];
        if cfg.packages.is_empty() {
            doc_args.push("--workspace".into());
        } else {
            for p in &cfg.packages {
                doc_args.push("-p".into());
                doc_args.push(p.clone());
            }
        }
        let doc_res = run_command(
            "cargo",
            &doc_args,
            &repo,
            &BTreeMap::new(),
            None,
            Some(Duration::from_secs(600)),
        );
        if !doc_res.passed() {
            let msg = format!(
                "doctests failed (exit={}):\n{}\n{}",
                doc_res.exit_code,
                output_tail(&doc_res.stdout),
                output_tail(&doc_res.stderr)
            );
            log_buf.push_str(&msg);
            if let Some(log) = &cfg.log_path {
                if let Some(parent) = log.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(log, &log_buf);
            }
            return Err(msg);
        }
        let doc_line = format!(
            "PASS doctests ({:.2}s)",
            doc_started.elapsed().as_secs_f64()
        );
        println!("{doc_line}");
        log_buf.push_str(&doc_line);
        log_buf.push('\n');
    }

    let footer = format!(
        "PASS xdremux-ci test-runner shard {}/{} ({} tests in {:.2}s)",
        cfg.shard_index,
        cfg.shard_total,
        total_tests,
        started.elapsed().as_secs_f64()
    );
    println!("{footer}");
    log_buf.push_str(&footer);
    log_buf.push('\n');
    if let Some(log) = &cfg.log_path {
        if let Some(parent) = log.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(log, &log_buf);
    }
    Ok(())
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let mut cfg = TestRunnerConfig {
        shard_index: 1,
        shard_total: 1,
        jobs: default_jobs(),
        include_doctests: false,
        macos_only: false,
        packages: Vec::new(),
        list_only: false,
        log_path: None,
    };
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--include-doctests" => cfg.include_doctests = true,
            "--macos-only" => cfg.macos_only = true,
            "--list-only" => cfg.list_only = true,
            "--shard" | "--jobs" | "-j" | "--packages" | "--log" => {
                let Some(val) = iter.next() else {
                    eprintln!("test-runner: {flag} requires a value");
                    return ExitCode::from(2);
                };
                match flag.as_str() {
                    "--shard" => match parse_shard(&val) {
                        Ok((i, n)) => {
                            cfg.shard_index = i;
                            cfg.shard_total = n;
                        }
                        Err(e) => {
                            eprintln!("test-runner: {e}");
                            return ExitCode::from(2);
                        }
                    },
                    "--jobs" | "-j" => match parse_jobs(&val) {
                        Ok(j) => cfg.jobs = j,
                        Err(e) => {
                            eprintln!("test-runner: {e}");
                            return ExitCode::from(2);
                        }
                    },
                    "--packages" => {
                        cfg.packages = val
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect();
                    }
                    "--log" => cfg.log_path = Some(PathBuf::from(val)),
                    _ => unreachable!(),
                }
            }
            other => {
                eprintln!("test-runner: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    match run(&cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("test-runner: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_form_exact_disjoint_partition_with_balanced_heavy_tests() {
        let heavy_bin = TestBinary {
            package: "xdremux-cli".into(),
            target: "unified_target".into(),
            manifest_dir: PathBuf::from("/fake/crates/xdremux-cli"),
            executable: PathBuf::from("/fake/unified_target"),
        };
        let fast_a = TestBinary {
            package: "xdremux-hdr".into(),
            target: "xdremux_hdr".into(),
            manifest_dir: PathBuf::from("/fake/crates/xdremux-hdr"),
            executable: PathBuf::from("/fake/hdr"),
        };
        let fast_b = TestBinary {
            package: "xdremux-heif".into(),
            target: "xdremux_heif".into(),
            manifest_dir: PathBuf::from("/fake/crates/xdremux-heif"),
            executable: PathBuf::from("/fake/heif"),
        };
        let fast_c = TestBinary {
            package: "xdremux-format".into(),
            target: "xdremux_format".into(),
            manifest_dir: PathBuf::from("/fake/crates/xdremux-format"),
            executable: PathBuf::from("/fake/format"),
        };
        let discovered = vec![
            (
                heavy_bin,
                (0..6).map(|i| format!("test_case_{i}")).collect::<Vec<_>>(),
            ),
            (fast_a, vec!["a".into(), "b".into()]),
            (fast_b, vec!["c".into()]),
            (fast_c, vec!["d".into()]),
        ];
        let all = build_work_items(&discovered, false);
        let mut union = BTreeSet::new();
        for s in 1..=3 {
            let shard = select_shard(&all, s, 3);
            let heavy_count = shard.iter().filter(|w| w.heavy).count();
            assert_eq!(heavy_count, 2, "each shard must get 2 of 6 heavy tests");
            for item in shard {
                assert!(union.insert(item.id), "duplicate item across shards");
            }
        }
        let all_ids: BTreeSet<String> = all.into_iter().map(|w| w.id).collect();
        assert_eq!(union, all_ids, "union of shards must equal unsharded set");
    }
}
