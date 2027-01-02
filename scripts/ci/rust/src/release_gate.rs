#![forbid(unsafe_code)]

//! Fail-closed release eligibility gate for an exact Git commit SHA.
//!
//! Replaces `scripts/distribution/release_gate.py`. Validates tag -> SemVer,
//! Cargo workspace member versions, `xdremux_py/__init__.py` version, bilingual
//! release notes (`## English` + `## 简体中文`), and GitHub Actions workflow &
//! check-run status (`ci.yml` + `exact-head` completed/success on exact SHA from
//! `push` or `workflow_dispatch`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::json::{self, obj, JsonValue};
use crate::process::run_command;

pub const REQUIRED_WORKFLOWS: [&str; 1] = [".github/workflows/ci.yml"];
pub const REQUIRED_NAMED_CHECKS: [&str; 1] = ["exact-head"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseMeta {
    pub tag: String,
    pub semver: String,
    pub notes: String,
    pub bilingual_notes: bool,
}

pub fn tag_to_semver(tag: &str) -> Result<String, String> {
    let trimmed = tag.trim();
    let rest = trimmed.strip_prefix('v').ok_or_else(|| {
        format!("Unsupported release tag format (expected vMAJOR.MINOR[.PATCH]): '{tag}'")
    })?;
    let parts: Vec<&str> = rest.split('.').collect();
    if !(parts.len() == 2 || parts.len() == 3)
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!(
            "Unsupported release tag format (expected vMAJOR.MINOR[.PATCH]): '{tag}'"
        ));
    }
    let major: u64 = parts[0].parse().map_err(|_| "invalid major version")?;
    let minor: u64 = parts[1].parse().map_err(|_| "invalid minor version")?;
    let patch: u64 = if parts.len() == 3 {
        parts[2].parse().map_err(|_| "invalid patch version")?
    } else {
        0
    };
    Ok(format!("{major}.{minor}.{patch}"))
}

fn parse_toml_quoted_value(line: &str, key: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn parse_workspace_members_and_version(
    cargo_toml: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let mut section = String::new();
    let mut workspace_version = None;
    let mut members = Vec::new();
    let mut in_members = false;

    for raw_line in cargo_toml.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_owned();
            in_members = false;
            continue;
        }
        if section == "workspace.package" {
            if let Some(v) = parse_toml_quoted_value(line, "version") {
                workspace_version = Some(v);
            }
        }
        if section == "workspace" {
            if line.starts_with("members") && line.contains('[') {
                in_members = true;
            }
            if in_members {
                let mut rest = line;
                while let Some(start) = rest.find('"') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('"') else {
                        break;
                    };
                    members.push(after[..end].to_owned());
                    rest = &after[end + 1..];
                }
                if line.contains(']') {
                    in_members = false;
                }
            }
        }
    }
    if members.is_empty() {
        return Err("Cargo workspace defines no members".into());
    }
    Ok((workspace_version, members))
}

fn parse_member_crate_version(
    manifest: &str,
    workspace_version: Option<&str>,
) -> Result<(String, String), String> {
    let mut in_package = false;
    let mut name = None;
    let mut version = None;
    for raw_line in manifest.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_package = line == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some(n) = parse_toml_quoted_value(line, "name") {
            name = Some(n);
        } else if let Some(v) = parse_toml_quoted_value(line, "version") {
            version = Some(v);
        } else if line.starts_with("version.workspace")
            || (line.starts_with("version") && line.contains("workspace") && line.contains("true"))
        {
            version = workspace_version.map(str::to_owned);
        }
    }
    let name = name.ok_or("member Cargo.toml missing [package].name")?;
    let version = version.ok_or_else(|| format!("crate {name} missing version"))?;
    Ok((name, version))
}

pub fn validate_release_metadata(
    repo: &Path,
    tag: &str,
    notes: &str,
) -> Result<ReleaseMeta, String> {
    let semver = tag_to_semver(tag)?;
    let repo_canon = fs::canonicalize(repo).map_err(|e| e.to_string())?;
    let resolved_notes = if notes.trim().is_empty() {
        format!("docs/releases/{tag}.md")
    } else {
        notes.trim().to_owned()
    };
    let notes_path = fs::canonicalize(repo_canon.join(&resolved_notes))
        .map_err(|_| format!("Missing or empty release notes file: {resolved_notes}"))?;
    if !notes_path.starts_with(&repo_canon) {
        return Err(format!(
            "Release notes path escapes repository: {resolved_notes}"
        ));
    }
    let notes_text = fs::read_to_string(&notes_path)
        .map_err(|e| format!("Cannot read release notes {resolved_notes}: {e}"))?;
    if notes_text.trim().is_empty() {
        return Err(format!(
            "Missing or empty release notes file: {resolved_notes}"
        ));
    }
    if !notes_text.contains("## English") || !notes_text.contains("## 简体中文") {
        return Err(format!(
            "Release notes {resolved_notes} must contain both '## English' and '## 简体中文' sections"
        ));
    }

    let root_toml = fs::read_to_string(repo_canon.join("Cargo.toml"))
        .map_err(|e| format!("cannot read Cargo.toml: {e}"))?;
    let (workspace_version, members) = parse_workspace_members_and_version(&root_toml)?;
    for member in members {
        let member_toml = fs::read_to_string(repo_canon.join(&member).join("Cargo.toml"))
            .map_err(|e| format!("cannot read {member}/Cargo.toml: {e}"))?;
        let (crate_name, crate_version) =
            parse_member_crate_version(&member_toml, workspace_version.as_deref())?;
        if crate_version != semver {
            return Err(format!(
                "Crate {crate_name} version '{crate_version}' does not match tag {tag} ({semver})"
            ));
        }
    }

    let py_init = repo_canon.join("xdremux_py/__init__.py");
    if py_init.is_file() {
        let py_text = fs::read_to_string(&py_init).map_err(|e| e.to_string())?;
        let py_version = py_text
            .lines()
            .find_map(|line| parse_toml_quoted_value(line, "__version__"));
        if py_version.as_deref() != Some(semver.as_str()) {
            return Err(format!(
                "xdremux_py version {:?} does not match tag {tag} ({semver})",
                py_version
            ));
        }
    }

    let rel_notes = notes_path
        .strip_prefix(&repo_canon)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .replace('\\', "/");

    Ok(ReleaseMeta {
        tag: tag.to_owned(),
        semver,
        notes: rel_notes,
        bilingual_notes: true,
    })
}

fn latest_run_for_workflow<'a>(
    workflow_runs: &'a [JsonValue],
    workflow_path: &str,
    sha: &str,
) -> Option<&'a JsonValue> {
    workflow_runs
        .iter()
        .filter(|run| {
            let path = run
                .get("path")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .split('@')
                .next()
                .unwrap_or("");
            let event = run.get("event").and_then(JsonValue::as_str).unwrap_or("");
            path == workflow_path
                && run.get("head_sha").and_then(JsonValue::as_str) == Some(sha)
                && matches!(event, "push" | "workflow_dispatch")
        })
        .max_by_key(|run| {
            (
                run.get("run_number")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(0),
                run.get("run_attempt")
                    .and_then(JsonValue::as_i64)
                    .unwrap_or(0),
            )
        })
}

pub fn evaluate_release_gate(
    workflow_runs: &[JsonValue],
    check_runs: &[JsonValue],
    sha: &str,
    meta: &ReleaseMeta,
) -> JsonValue {
    let mut problems: Vec<String> = Vec::new();
    let mut workflows_report: Vec<JsonValue> = Vec::new();

    for workflow_path in REQUIRED_WORKFLOWS {
        if let Some(run) = latest_run_for_workflow(workflow_runs, workflow_path, sha) {
            let status = run.get("status").and_then(JsonValue::as_str).unwrap_or("");
            let conclusion = run.get("conclusion").and_then(JsonValue::as_str);
            let ok = status == "completed" && conclusion == Some("success");
            let id = run.get("id").cloned().unwrap_or(JsonValue::Null);
            let url = run.get("html_url").cloned().unwrap_or(JsonValue::Null);
            if !ok {
                problems.push(format!(
                    "{workflow_path} run {} on {sha} is {status}/{} (requires completed/success)",
                    id.to_compact_string(),
                    conclusion.unwrap_or("None")
                ));
            }
            workflows_report.push(obj([
                ("path", JsonValue::String(workflow_path.to_owned())),
                ("id", id),
                ("url", url),
                ("head_sha", JsonValue::String(sha.to_owned())),
                ("status", JsonValue::String(status.to_owned())),
                (
                    "conclusion",
                    conclusion
                        .map(|s| JsonValue::String(s.to_owned()))
                        .unwrap_or(JsonValue::Null),
                ),
                ("passed", JsonValue::Bool(ok)),
            ]));
        } else {
            problems.push(format!(
                "No push/workflow_dispatch run for {workflow_path} on exact SHA {sha}; dispatch it on this commit before releasing"
            ));
            workflows_report.push(obj([
                ("path", JsonValue::String(workflow_path.to_owned())),
                ("status", JsonValue::String("missing".to_owned())),
                ("passed", JsonValue::Bool(false)),
            ]));
        }
    }

    let mut latest_by_name: BTreeMap<String, &JsonValue> = BTreeMap::new();
    for check in check_runs {
        if check.get("head_sha").and_then(JsonValue::as_str) != Some(sha) {
            continue;
        }
        let name = check.get("name").and_then(JsonValue::as_str).unwrap_or("");
        let id = check.get("id").and_then(JsonValue::as_i64).unwrap_or(0);
        let replace = latest_by_name
            .get(name)
            .is_none_or(|prev| id > prev.get("id").and_then(JsonValue::as_i64).unwrap_or(0));
        if replace {
            latest_by_name.insert(name.to_owned(), check);
        }
    }

    let mut checks_report: Vec<JsonValue> = Vec::new();
    for name in REQUIRED_NAMED_CHECKS {
        let check = latest_by_name.get(name).copied();
        let status = check.and_then(|c| c.get("status").and_then(JsonValue::as_str));
        let conclusion = check.and_then(|c| c.get("conclusion").and_then(JsonValue::as_str));
        let ok = status == Some("completed") && conclusion == Some("success");
        if !ok {
            let state = match check {
                None => "missing".to_owned(),
                Some(_) => format!(
                    "{}/{}",
                    status.unwrap_or("None"),
                    conclusion.unwrap_or("None")
                ),
            };
            problems.push(format!(
                "Required check '{name}' on {sha} is {state} (requires completed/success)"
            ));
        }
        checks_report.push(obj([
            ("name", JsonValue::String(name.to_owned())),
            (
                "status",
                JsonValue::String(status.unwrap_or("missing").to_owned()),
            ),
            (
                "conclusion",
                conclusion
                    .map(|s| JsonValue::String(s.to_owned()))
                    .unwrap_or(JsonValue::Null),
            ),
            ("passed", JsonValue::Bool(ok)),
        ]));
    }

    let passed = problems.is_empty();
    obj([
        ("schema_version", JsonValue::Int(1)),
        ("sha", JsonValue::String(sha.to_owned())),
        ("tag", JsonValue::String(meta.tag.clone())),
        ("semver", JsonValue::String(meta.semver.clone())),
        ("notes", JsonValue::String(meta.notes.clone())),
        ("bilingual_notes", JsonValue::Bool(meta.bilingual_notes)),
        ("workflows", JsonValue::Array(workflows_report)),
        ("required_checks", JsonValue::Array(checks_report)),
        (
            "problems",
            JsonValue::Array(problems.into_iter().map(JsonValue::String).collect()),
        ),
        ("passed", JsonValue::Bool(passed)),
    ])
}

fn github_get_json(repo_slug: &str, token: &str, api_path: &str) -> Result<JsonValue, String> {
    if !repo_slug.contains('/') {
        return Err(format!(
            "GITHUB_REPOSITORY must be owner/repo, got '{repo_slug}'"
        ));
    }
    if token.is_empty() {
        return Err("GH_TOKEN or GITHUB_TOKEN is required to query GitHub Actions".into());
    }
    let url = format!("https://api.github.com/repos/{repo_slug}{api_path}");
    // Pass Authorization header via curl `-K -` stdin so tokens never appear in argv.
    let curl_config = format!(
        "header = \"Accept: application/vnd.github+json\"\n\
         header = \"Authorization: Bearer {token}\"\n\
         header = \"X-GitHub-Api-Version: 2022-11-28\"\n\
         header = \"User-Agent: xdremux-release-gate\"\n\
         url = \"{url}\"\n"
    );
    let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
    let args = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        "60",
        "-K",
        "-",
    ]
    .map(str::to_owned);
    let res = run_command(
        curl,
        &args,
        &env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        &BTreeMap::new(),
        Some(curl_config.as_bytes()),
        Some(Duration::from_secs(70)),
    );
    if !res.passed() {
        return Err(format!(
            "GitHub API {api_path} failed (exit={}): {}",
            res.exit_code,
            res.stderr.trim()
        ));
    }
    json::parse(&res.stdout)
}

fn fetch_workflow_runs(repo_slug: &str, token: &str, sha: &str) -> Result<Vec<JsonValue>, String> {
    let mut runs = Vec::new();
    for page in 1..=5 {
        let data = github_get_json(
            repo_slug,
            token,
            &format!(
                "/actions/runs?head_sha={sha}&per_page=100&page={page}&exclude_pull_requests=true"
            ),
        )?;
        let batch = data
            .get("workflow_runs")
            .and_then(JsonValue::as_array)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let count = batch.len();
        for run in batch {
            if run.get("head_sha").and_then(JsonValue::as_str) == Some(sha) {
                runs.push(run);
            }
        }
        if count < 100 {
            break;
        }
    }
    Ok(runs)
}

fn fetch_check_runs(repo_slug: &str, token: &str, sha: &str) -> Result<Vec<JsonValue>, String> {
    let mut checks = Vec::new();
    for page in 1..=10 {
        let data = github_get_json(
            repo_slug,
            token,
            &format!("/commits/{sha}/check-runs?per_page=100&page={page}"),
        )?;
        let batch = data
            .get("check_runs")
            .and_then(JsonValue::as_array)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let count = batch.len();
        for check in batch {
            if check.get("head_sha").and_then(JsonValue::as_str) == Some(sha) {
                checks.push(check);
            }
        }
        if count < 100 {
            break;
        }
    }
    Ok(checks)
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let mut iter = args.into_iter();
    let mut repo = PathBuf::from(".");
    let mut sha: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut notes = String::new();
    let mut output: Option<PathBuf> = None;
    while let Some(flag) = iter.next() {
        let Some(val) = iter.next() else {
            eprintln!("release-gate: {flag} requires a value");
            return ExitCode::from(2);
        };
        match flag.as_str() {
            "--repo" => repo = PathBuf::from(val),
            "--sha" => sha = Some(val),
            "--tag" => tag = Some(val),
            "--notes" => notes = val,
            "--output" => output = Some(PathBuf::from(val)),
            other => {
                eprintln!("release-gate: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(sha), Some(tag)) = (sha, tag) else {
        eprintln!("usage: xdremux-ci release-gate --repo <dir> --sha <sha> --tag <vX.Y> [--notes <path>] [--output <path>]");
        return ExitCode::from(2);
    };
    let meta = match validate_release_metadata(&repo, &tag, &notes) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("release-gate: {e}");
            return ExitCode::FAILURE;
        }
    };
    let repo_slug = env::var("GITHUB_REPOSITORY").unwrap_or_else(|_| "21Z121Z1/XDRemux".to_owned());
    let token = env::var("GH_TOKEN")
        .or_else(|_| env::var("GITHUB_TOKEN"))
        .unwrap_or_default();
    let (workflow_runs, check_runs) = match (
        fetch_workflow_runs(&repo_slug, &token, &sha),
        fetch_check_runs(&repo_slug, &token, &sha),
    ) {
        (Ok(w), Ok(c)) => (w, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("release-gate: {e}");
            return ExitCode::FAILURE;
        }
    };
    let report = evaluate_release_gate(&workflow_runs, &check_runs, &sha, &meta);
    let payload = report.to_pretty_string();
    if let Some(path) = output {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(&path, &payload) {
            eprintln!("release-gate: cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }
    print!("{payload}");
    if report.get("passed").and_then(JsonValue::as_bool) != Some(true) {
        eprintln!("Release eligibility gate failed for exact SHA {sha}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "7ede8c74fb2061653f5be3ad6f347bf89a0cec41";
    const OTHER_SHA: &str = "0000000000000000000000000000000000000000";

    fn meta() -> ReleaseMeta {
        ReleaseMeta {
            tag: "v1.5".to_owned(),
            semver: "1.5.0".to_owned(),
            notes: "docs/releases/v1.5.md".to_owned(),
            bilingual_notes: true,
        }
    }

    fn make_run(
        path: &str,
        event: &str,
        sha: &str,
        num: i64,
        status: &str,
        conclusion: &str,
    ) -> JsonValue {
        obj([
            ("id", JsonValue::Int(100 + num)),
            ("run_number", JsonValue::Int(num)),
            ("run_attempt", JsonValue::Int(1)),
            ("path", JsonValue::String(path.to_owned())),
            ("head_sha", JsonValue::String(sha.to_owned())),
            ("event", JsonValue::String(event.to_owned())),
            ("status", JsonValue::String(status.to_owned())),
            ("conclusion", JsonValue::String(conclusion.to_owned())),
        ])
    }

    fn make_check(name: &str, sha: &str, id: i64, status: &str, conclusion: &str) -> JsonValue {
        obj([
            ("id", JsonValue::Int(id)),
            ("name", JsonValue::String(name.to_owned())),
            ("head_sha", JsonValue::String(sha.to_owned())),
            ("status", JsonValue::String(status.to_owned())),
            ("conclusion", JsonValue::String(conclusion.to_owned())),
        ])
    }

    #[test]
    fn release_gate_accepts_push_and_dispatch_on_exact_sha() {
        assert_eq!(REQUIRED_WORKFLOWS, [".github/workflows/ci.yml"]);
        assert_eq!(REQUIRED_NAMED_CHECKS, ["exact-head"]);

        for event in ["push", "workflow_dispatch"] {
            let runs = [make_run(
                ".github/workflows/ci.yml",
                event,
                SHA,
                10,
                "completed",
                "success",
            )];
            let checks = [make_check("exact-head", SHA, 500, "completed", "success")];
            let report = evaluate_release_gate(&runs, &checks, SHA, &meta());
            assert_eq!(
                report.get("passed").and_then(JsonValue::as_bool),
                Some(true)
            );
        }
    }

    #[test]
    fn release_gate_rejects_cancelled_missing_skipped_foreign_and_pr_runs() {
        let good_runs = [make_run(
            ".github/workflows/ci.yml",
            "push",
            SHA,
            10,
            "completed",
            "success",
        )];
        let good_checks = [make_check("exact-head", SHA, 500, "completed", "success")];

        // Cancelled workflow
        let bad = [make_run(
            ".github/workflows/ci.yml",
            "push",
            SHA,
            10,
            "completed",
            "cancelled",
        )];
        assert_eq!(
            evaluate_release_gate(&bad, &good_checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Cancelled check
        let bad_c = [make_check("exact-head", SHA, 500, "completed", "cancelled")];
        assert_eq!(
            evaluate_release_gate(&good_runs, &bad_c, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Skipped check
        let skip_c = [make_check("exact-head", SHA, 500, "completed", "skipped")];
        assert_eq!(
            evaluate_release_gate(&good_runs, &skip_c, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Missing runs or checks
        assert_eq!(
            evaluate_release_gate(&[], &good_checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            evaluate_release_gate(&good_runs, &[], SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Foreign SHA
        let foreign_r = [make_run(
            ".github/workflows/ci.yml",
            "push",
            OTHER_SHA,
            10,
            "completed",
            "success",
        )];
        let foreign_c = [make_check(
            "exact-head",
            OTHER_SHA,
            500,
            "completed",
            "success",
        )];
        assert_eq!(
            evaluate_release_gate(&foreign_r, &foreign_c, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Pull request event cannot satisfy push/workflow_dispatch
        let pr_r = [make_run(
            ".github/workflows/ci.yml",
            "pull_request",
            SHA,
            10,
            "completed",
            "success",
        )];
        assert_eq!(
            evaluate_release_gate(&pr_r, &good_checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );

        // Latest run must succeed
        let newer_fail = [
            make_run(
                ".github/workflows/ci.yml",
                "push",
                SHA,
                10,
                "completed",
                "success",
            ),
            make_run(
                ".github/workflows/ci.yml",
                "push",
                SHA,
                99,
                "completed",
                "failure",
            ),
        ];
        assert_eq!(
            evaluate_release_gate(&newer_fail, &good_checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(false))
        );
        let newer_ok = [
            newer_fail[0].clone(),
            newer_fail[1].clone(),
            make_run(
                ".github/workflows/ci.yml",
                "push",
                SHA,
                100,
                "completed",
                "success",
            ),
        ];
        assert_eq!(
            evaluate_release_gate(&newer_ok, &good_checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(true))
        );
    }

    #[test]
    fn non_gate_workflows_do_not_block_release_gate() {
        let runs = [
            make_run(
                ".github/workflows/ci.yml",
                "push",
                SHA,
                10,
                "completed",
                "success",
            ),
            make_run(
                ".github/workflows/rust-cli-core.yml",
                "workflow_dispatch",
                SHA,
                5,
                "completed",
                "cancelled",
            ),
            make_run(
                ".github/workflows/performance.yml",
                "workflow_dispatch",
                SHA,
                5,
                "completed",
                "failure",
            ),
        ];
        let checks = [
            make_check("exact-head", SHA, 500, "completed", "success"),
            make_check(
                "portable-cli (windows-latest)",
                SHA,
                800,
                "completed",
                "failure",
            ),
        ];
        assert_eq!(
            evaluate_release_gate(&runs, &checks, SHA, &meta()).get("passed"),
            Some(&JsonValue::Bool(true))
        );
    }

    #[test]
    fn tag_to_semver_parses_two_and_three_component_tags() {
        assert_eq!(tag_to_semver("v1.5").unwrap(), "1.5.0");
        assert_eq!(tag_to_semver("v1.5.2").unwrap(), "1.5.2");
        assert!(tag_to_semver("1.5").is_err());
        assert!(tag_to_semver("v1.5-rc1").is_err());
    }
}
