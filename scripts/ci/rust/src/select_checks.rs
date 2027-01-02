#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use crate::git::{git_raw, repository_root, resolve_commit};

const RULES: &str = include_str!("../../check-selection.tsv");
pub const RESEARCH_JOBS: [&str; 8] = [
    "portable-evidence",
    "video-carrier",
    "coreml-candidate",
    "texture-probe-build",
    "styles-version-control",
    "style-tone-response",
    "system-heif-hdr-api",
    "pvt-native-import",
];

// Only strictly non-Apple, portable-only subtrees may omit the xcode-27
// `apple-native` job on pull_request events. Shared crates (cli, runtime,
// engine, codec, heif, motion-photo), build/lock files, Apple sources, CI
// config, fixtures, and unknown paths always keep `apple_native=true`.
// `push` (main) and `workflow_dispatch` ALWAYS keep `apple_native=true`.
const PORTABLE_ONLY_PREFIXES: [&[u8]; 9] = [
    b"crates/xdremux-classification/",
    b"crates/xdremux-container/",
    b"crates/xdremux-format/",
    b"crates/xdremux-hdr/",
    b"crates/xdremux-metadata/",
    b"crates/xdremux-source/",
    b"crates/xdremux-infer/",
    b"models/",
    b"docs/",
];

const PORTABLE_ONLY_EXACT: [&[u8]; 7] = [
    b"scripts/distribution/linux.py",
    b"scripts/distribution/windows.py",
    b"scripts/distribution/setup-msvc.ps1",
    b"scripts/distribution/fetch_onnxruntime.py",
    b"tests/test_cross_platform_distribution.py",
    b"tests/test_fetch_onnxruntime.py",
    b"tests/test_categorization_documentation.py",
];

#[derive(Debug)]
enum Error {
    Input(String),
    Operation(String),
}

struct Request {
    base: String,
    head: String,
    event: String,
    manual: bool,
    research_job: Option<String>,
    draft: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Request, Error> {
    let mut args = args.into_iter();
    let (mut base, mut head, mut event, mut research_job, mut draft) =
        (None, None, None, None, None);
    while let Some(option) = args.next() {
        let slot = match option.as_str() {
            "--base" => &mut base,
            "--head" => &mut head,
            "--event" => &mut event,
            "--research-job" => &mut research_job,
            "--draft" => &mut draft,
            _ => return Err(Error::Input(format!("unexpected option {option}"))),
        };
        *slot = Some(
            args.next()
                .ok_or_else(|| Error::Input(format!("{option} requires a value")))?,
        );
    }
    let required = |name: &str, value: Option<String>| {
        value.ok_or_else(|| Error::Input(format!("{name} is required")))
    };
    let event = required("--event", event)?;
    let manual = match event.as_str() {
        "workflow_dispatch" => true,
        "pull_request" | "push" => false,
        _ => return Err(Error::Input(format!("unsupported event {event}"))),
    };
    let research_job = research_job.filter(|job| !job.is_empty());
    if let Some(job) = &research_job {
        if !manual {
            return Err(Error::Input(
                "research job selection requires a manual run".into(),
            ));
        }
        if job != "all" && !RESEARCH_JOBS.contains(&job.as_str()) {
            return Err(Error::Input(format!("unknown research job: {job}")));
        }
    }
    let draft = match draft.as_deref() {
        None | Some("false") => false,
        Some("true") if event == "pull_request" => true,
        Some("true") => {
            return Err(Error::Input(
                "--draft true is only valid for pull_request events".into(),
            ))
        }
        Some(other) => {
            return Err(Error::Input(format!(
                "expected true or false for --draft, got {other}"
            )))
        }
    };
    Ok(Request {
        base: required("--base", base)?,
        head: required("--head", head)?,
        event,
        manual,
        research_job: research_job.filter(|job| job != "all"),
        draft,
    })
}

pub fn glob_matches(pattern: &[u8], path: &[u8]) -> bool {
    let (mut pattern_index, mut path_index) = (0, 0);
    let mut star = None;
    while path_index < path.len() {
        match pattern.get(pattern_index) {
            Some(b'*') => {
                pattern_index += 1;
                star = Some((pattern_index, path_index));
            }
            Some(byte) if *byte == path[path_index] => {
                pattern_index += 1;
                path_index += 1;
            }
            _ => {
                let Some((resume_pattern, consumed_path)) = star else {
                    return false;
                };
                pattern_index = resume_pattern;
                path_index = consumed_path + 1;
                star = Some((pattern_index, path_index));
            }
        }
    }
    pattern[pattern_index..].iter().all(|byte| *byte == b'*')
}

fn is_portable_only_path(path: &[u8]) -> bool {
    PORTABLE_ONLY_EXACT.contains(&path)
        || PORTABLE_ONLY_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

pub fn select(
    diff: &[u8],
    manual: bool,
    is_push: bool,
    research_job: Option<&str>,
    draft: bool,
) -> Result<Vec<(&'static str, &'static str)>, String> {
    // Git's NUL-delimited names can contain whitespace or non-UTF-8 bytes.
    // The rules are ASCII and '*' matches across directory boundaries.
    let paths: Vec<_> = diff
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty() && !path.ends_with(b".md"))
        .collect();
    let mut selected = [false; RESEARCH_JOBS.len()];
    let mut configured = [false; RESEARCH_JOBS.len()];
    for line in RULES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (job, pattern) = line
            .split_once('\t')
            .ok_or_else(|| format!("invalid check-selection rule: {line}"))?;
        if pattern.is_empty() || !pattern.is_ascii() || pattern.contains(['?', '[', '\t']) {
            return Err(format!("unsupported path pattern: {pattern}"));
        }
        let matches = paths
            .iter()
            .any(|path| glob_matches(pattern.as_bytes(), path));
        let index = RESEARCH_JOBS
            .iter()
            .position(|name| *name == job)
            .ok_or_else(|| format!("unknown research job: {job}"))?;
        configured[index] = true;
        selected[index] |= matches;
    }
    if configured.contains(&false) {
        return Err("check-selection rules are incomplete".into());
    }
    let pvt_only = !manual
        && !paths.is_empty()
        && paths.iter().all(|path| {
            path.starts_with(b"scripts/apple/pvt_native_import/")
                || path.starts_with(b"tests/fixtures/pvt_boot_status/")
                || (glob_matches(b"tests/test_pvt*.py", path)
                    && !path[b"tests/".len()..].contains(&b'/'))
        });
    let product = manual || (!paths.is_empty() && !pvt_only);
    // Only an exclusively Apple-side diff can narrow the portability matrix.
    // Unknown files and either side of a cross-platform move retain all hosts.
    let apple_only = !paths.is_empty()
        && paths.iter().all(|path| {
            *path == b"Package.swift"
                || path.starts_with(b"Sources/")
                || path.starts_with(b"scripts/apple/")
        });
    // Only strictly non-Apple portable-only PR diffs skip `apple-native`.
    // Main pushes and manual dispatches always exercise `apple-native`.
    let portable_only_pr =
        !manual && !is_push && !paths.is_empty() && paths.iter().all(|p| is_portable_only_path(p));
    let apple_native = product && (manual || is_push || !portable_only_pr);
    let boolean = |value| if value { "true" } else { "false" };
    let mut outputs = vec![
        (
            "runner",
            if apple_native {
                "xcode-27"
            } else {
                "ubuntu-latest"
            },
        ),
        (
            "plan",
            if product {
                "product"
            } else if pvt_only {
                "pvt"
            } else {
                "documentation"
            },
        ),
        ("product", boolean(product)),
        ("apple_native", boolean(apple_native)),
        ("portable", boolean(manual || !apple_only)),
    ];
    outputs.extend(
        RESEARCH_JOBS
            .into_iter()
            .zip(selected)
            .map(|(job, matched)| {
                (
                    job,
                    boolean(research_job.map_or(
                        // The PVT plan owns standalone replays without the training stack.
                        // Draft PRs defer non-portable experiments until ready_for_review.
                        manual
                            || (!(draft && job != "portable-evidence")
                                && matched
                                && !(pvt_only && job == "portable-evidence")),
                        |requested| requested == job,
                    )),
                )
            }),
    );
    Ok(outputs)
}

fn run_in_repo(repo: &Path, request: Request) -> Result<Vec<(String, String)>, Error> {
    let head = resolve_commit(repo, &request.head).map_err(Error::Operation)?;
    if head != resolve_commit(repo, "HEAD").map_err(Error::Operation)? {
        return Err(Error::Input(
            "the checkout does not match the requested head".into(),
        ));
    }
    let base = if request.base.is_empty() {
        if !request.manual {
            return Err(Error::Input(
                "automatic runs require the event base commit".into(),
            ));
        }
        resolve_commit(repo, "HEAD^").map_err(Error::Operation)?
    } else {
        resolve_commit(repo, &request.base).map_err(Error::Operation)?
    };
    let merge = git_raw(repo, &["merge-base", &base, &head]).map_err(Error::Operation)?;
    let merge = String::from_utf8_lossy(&merge);
    // Renames keep both the removed and added path visible to their owners.
    let diff = git_raw(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "--diff-filter=ACDMRTUXB",
            merge.trim(),
            &head,
            "--",
        ],
    )
    .map_err(Error::Operation)?;
    let outputs = select(
        &diff,
        request.manual,
        request.event == "push",
        request.research_job.as_deref(),
        request.draft,
    )
    .map_err(Error::Operation)?;
    let mut lines = Vec::with_capacity(outputs.len() + 1);
    lines.push(("base".to_owned(), base));
    for (name, value) in outputs {
        lines.push((name.to_owned(), value.to_owned()));
    }
    Ok(lines)
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let result = parse_args(args).and_then(|req| {
        let repo = repository_root().map_err(Error::Operation)?;
        run_in_repo(&repo, req)
    });
    match result {
        Ok(lines) => {
            for (name, value) in lines {
                println!("{name}={value}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            let (message, code) = match error {
                Error::Input(message) => (message, 2),
                Error::Operation(message) => (message, 1),
            };
            eprintln!("select-checks: {message}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::process::{Command, Stdio};

    fn map_of(outputs: Vec<(&'static str, &'static str)>) -> BTreeMap<&'static str, &'static str> {
        outputs.into_iter().collect()
    }

    #[test]
    fn glob_matches_whole_paths_across_directories() {
        assert!(glob_matches(b"research/**", b"research/a/b\xff"));
        assert!(glob_matches(
            b"tests/test_pvt*.py",
            b"tests/test_pvt_new.py"
        ));
        assert!(!glob_matches(
            b"tests/test_pvt*.py",
            b"tests/test_pvt_new.py.tmp"
        ));
        assert!(!glob_matches(b"research/**", b"research-extra/notes"));
    }

    #[test]
    fn shared_configuration_runs_portable_tests_and_docs_alone_select_none() {
        for (files, plan, selected) in [
            (b"docs/README.md\0".as_slice(), "documentation", "false"),
            (
                b"scripts/ci/rust/src/select_checks.rs\0".as_slice(),
                "product",
                "true",
            ),
        ] {
            let outputs = select(files, false, false, None, false).expect("rules must be valid");
            let map = map_of(outputs);
            assert_eq!(map["plan"], plan);
            for job in RESEARCH_JOBS {
                assert_eq!(
                    map[job],
                    if job == "portable-evidence" {
                        selected
                    } else {
                        "false"
                    }
                );
            }
        }
    }

    #[test]
    fn portable_only_pr_skips_apple_native_while_main_push_and_shared_core_keep_it() {
        let portable = map_of(
            select(
                b"crates/xdremux-classification/src/lib.rs\0crates/xdremux-infer/src/main.rs\0scripts/distribution/windows.py\0",
                false,
                false,
                None,
                false,
            )
            .unwrap(),
        );
        assert_eq!(portable["plan"], "product");
        assert_eq!(portable["product"], "true");
        assert_eq!(portable["apple_native"], "false");
        assert_eq!(portable["runner"], "ubuntu-latest");
        assert_eq!(portable["portable"], "true");

        // On main push, even portable-only diffs still run full apple-native!
        let main_push = map_of(
            select(
                b"crates/xdremux-classification/src/lib.rs\0",
                false,
                true,
                None,
                false,
            )
            .unwrap(),
        );
        assert_eq!(main_push["apple_native"], "true");
        assert_eq!(main_push["runner"], "xcode-27");

        // Shared core, Cargo.lock, Apple sources, CI config, or unknown files always keep apple_native=true.
        for path in [
            b"crates/xdremux-cli/src/lib.rs\0".as_slice(),
            b"crates/xdremux-runtime/src/lib.rs\0",
            b"crates/xdremux-heif/src/styles.rs\0",
            b"Cargo.lock\0",
            b"Package.swift\0",
            b"Sources/XDRemuxAppleAdapter/main.swift\0",
            b"scripts/ci/product-plan.json\0",
            b"unknown.file\0",
        ] {
            let map = map_of(select(path, false, false, None, false).unwrap());
            assert_eq!(
                map["apple_native"],
                "true",
                "expected apple_native=true for {}",
                String::from_utf8_lossy(path)
            );
            assert_eq!(map["runner"], "xcode-27");
        }
    }

    #[test]
    fn apple_only_pr_narrows_portability_matrix_unless_shared_file_added() {
        let apple = map_of(
            select(
                b"Sources/XDRemuxAppleAdapter/main.swift\0Package.swift\0scripts/apple/live_style_headless.m\0docs/cli.md\0",
                false,
                false,
                None,
                false,
            )
            .unwrap(),
        );
        assert_eq!(apple["product"], "true");
        assert_eq!(apple["apple_native"], "true");
        assert_eq!(apple["portable"], "false");

        let manual = map_of(
            select(
                b"Sources/XDRemuxAppleAdapter/main.swift\0",
                true,
                false,
                None,
                false,
            )
            .unwrap(),
        );
        assert_eq!(manual["portable"], "true");
    }

    #[test]
    fn pvt_replay_only_selects_pvt_plan_without_apple_native() {
        let pvt = map_of(
            select(
                b"tests/test_pvt_reader.py\0tests/fixtures/pvt_boot_status/ready.txt\0README.md\0",
                false,
                false,
                None,
                false,
            )
            .unwrap(),
        );
        assert_eq!(pvt["plan"], "pvt");
        assert_eq!(pvt["product"], "false");
        assert_eq!(pvt["apple_native"], "false");
        assert_eq!(pvt["runner"], "ubuntu-latest");
    }

    #[test]
    fn manual_selection_is_limited_to_known_research_jobs() {
        let request = |event, job| {
            parse_args(
                [
                    "--base",
                    "",
                    "--head",
                    "HEAD",
                    "--event",
                    event,
                    "--research-job",
                    job,
                ]
                .map(str::to_owned),
            )
        };
        let paths = b".github/workflows/research.yml\0";
        for job in RESEARCH_JOBS {
            let args = request("workflow_dispatch", job).unwrap();
            let outputs = select(
                paths,
                args.manual,
                false,
                args.research_job.as_deref(),
                args.draft,
            )
            .unwrap();
            assert_eq!(
                outputs
                    .iter()
                    .filter(|(name, value)| RESEARCH_JOBS.contains(name) && *value == "true")
                    .collect::<Vec<_>>(),
                [&(job, "true")]
            );
        }
        let all = request("workflow_dispatch", "all").unwrap();
        assert!(select(
            paths,
            all.manual,
            false,
            all.research_job.as_deref(),
            all.draft
        )
        .unwrap()
        .iter()
        .filter(|(name, _)| RESEARCH_JOBS.contains(name))
        .all(|(_, value)| *value == "true"));
        assert!(request("workflow_dispatch", "unknown-job").is_err());
        assert!(request("pull_request", "pvt-native-import").is_err());
    }

    #[test]
    fn draft_pull_requests_defer_non_portable_research_only() {
        let draft_args = |event: &str, value: &str| {
            parse_args(
                [
                    "--base", "abc", "--head", "def", "--event", event, "--draft", value,
                ]
                .map(str::to_owned),
            )
        };
        let pr = draft_args("pull_request", "true").expect("draft PR flag is valid");
        assert!(pr.draft);
        let paths = b"scripts/apple/check_style_tone_response.py\0scripts/ci/product-plan.json\0";
        let full = select(paths, false, false, None, false).unwrap();
        let draft = select(
            paths,
            pr.manual,
            false,
            pr.research_job.as_deref(),
            pr.draft,
        )
        .unwrap();
        for ((name, full_value), (draft_name, draft_value)) in full.iter().zip(draft.iter()) {
            assert_eq!(name, draft_name);
            if *name == "style-tone-response" {
                assert_eq!(*full_value, "true");
                assert_eq!(*draft_value, "false");
            } else {
                assert_eq!(
                    full_value, draft_value,
                    "non-experiment output {name} unchanged"
                );
            }
        }
        assert!(draft_args("push", "true").is_err());
        assert!(draft_args("workflow_dispatch", "true").is_err());
        assert!(draft_args("pull_request", "yes").is_err());
    }

    #[test]
    fn git_rename_out_of_product_keeps_removed_owner_visible() {
        let temp = std::env::temp_dir().join(format!("xdremux-ci-select-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(&temp)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stderr)
            );
            String::from_utf8_lossy(&status.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Select Test"]);
        git(&["config", "user.email", "select@example.invalid"]);
        fs::create_dir_all(temp.join("crates/xdremux-runtime/src")).unwrap();
        fs::write(temp.join("crates/xdremux-runtime/src/lib.rs"), "// a\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["mv", "crates/xdremux-runtime/src/lib.rs", "retired.md"]);
        git(&["commit", "-qm", "move"]);
        let head = git(&["rev-parse", "HEAD"]);

        let req = parse_args(
            ["--base", &base, "--head", &head, "--event", "pull_request"].map(str::to_owned),
        )
        .unwrap();
        let lines = run_in_repo(&temp, req).unwrap();
        let map: BTreeMap<String, String> = lines.into_iter().collect();
        assert_eq!(map["product"], "true");
        assert_eq!(map["apple_native"], "true");
        let _ = fs::remove_dir_all(&temp);
    }
}
