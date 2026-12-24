#![forbid(unsafe_code)]

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const RULES: &str = include_str!("../../check-selection.tsv");
const RESEARCH_JOBS: [&str; 8] = [
    "portable-evidence",
    "video-carrier",
    "coreml-candidate",
    "texture-probe-build",
    "styles-version-control",
    "style-tone-response",
    "system-heif-hdr-api",
    "pvt-native-import",
];

#[derive(Debug)]
enum Error {
    Input(String),
    Operation(String),
}

struct Request {
    base: String,
    head: String,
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
        manual,
        research_job: research_job.filter(|job| job != "all"),
        draft,
    })
}

fn git(directory: &Path, args: &[&str]) -> Result<Vec<u8>, Error> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .map_err(|error| Error::Operation(format!("cannot run Git: {error}")))?;
    if !output.status.success() {
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Operation(format!(
            "git {} failed: {}",
            args.join(" "),
            diagnostics.trim()
        )));
    }
    Ok(output.stdout)
}

fn repository_root() -> Result<PathBuf, Error> {
    let cwd = env::current_dir().map_err(|error| Error::Operation(error.to_string()))?;
    let root = git(&cwd, &["rev-parse", "--show-toplevel"])?;
    let root = root
        .strip_suffix(b"\r\n")
        .or_else(|| root.strip_suffix(b"\n"))
        .unwrap_or(&root);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(root)))
    }
    #[cfg(not(unix))]
    {
        let root =
            std::str::from_utf8(root).map_err(|error| Error::Operation(error.to_string()))?;
        Ok(PathBuf::from(root))
    }
}

fn resolve_commit(repo: &Path, rev: &str) -> Result<String, Error> {
    let output = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    Ok(String::from_utf8_lossy(&output).trim().to_owned())
}

fn glob_matches(pattern: &[u8], path: &[u8]) -> bool {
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

fn select(
    diff: &[u8],
    manual: bool,
    research_job: Option<&str>,
    draft: bool,
) -> Result<Vec<(&'static str, &'static str)>, Error> {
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
            .ok_or_else(|| Error::Operation(format!("invalid check-selection rule: {line}")))?;
        if pattern.is_empty() || !pattern.is_ascii() || pattern.contains(['?', '[', '\t']) {
            return Err(Error::Operation(format!(
                "unsupported path pattern: {pattern}"
            )));
        }
        let matches = paths
            .iter()
            .any(|path| glob_matches(pattern.as_bytes(), path));
        let index = RESEARCH_JOBS
            .iter()
            .position(|name| *name == job)
            .ok_or_else(|| Error::Operation(format!("unknown research job: {job}")))?;
        configured[index] = true;
        selected[index] |= matches;
    }
    if configured.contains(&false) {
        return Err(Error::Operation(
            "check-selection rules are incomplete".into(),
        ));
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
    let boolean = |value| if value { "true" } else { "false" };
    let mut outputs = vec![
        ("runner", if product { "xcode-27" } else { "ubuntu-latest" }),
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

fn run(request: Request) -> Result<(), Error> {
    let repo = repository_root()?;
    let head = resolve_commit(&repo, &request.head)?;
    if head != resolve_commit(&repo, "HEAD")? {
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
        resolve_commit(&repo, "HEAD^")?
    } else {
        resolve_commit(&repo, &request.base)?
    };
    let merge = git(&repo, &["merge-base", &base, &head])?;
    let merge = String::from_utf8_lossy(&merge);
    // Renames keep both the removed and added path visible to their owners.
    let diff = git(
        &repo,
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
    )?;
    let outputs = select(
        &diff,
        request.manual,
        request.research_job.as_deref(),
        request.draft,
    )?;
    println!("base={base}");
    for (name, value) in outputs {
        println!("{name}={value}");
    }
    Ok(())
}

fn main() -> ExitCode {
    match parse_args(env::args().skip(1)).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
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
            let outputs = select(files, false, None, false).expect("rules must be valid");
            assert_eq!(outputs[1], ("plan", plan));
            assert!(outputs
                .iter()
                .filter(|(job, _)| RESEARCH_JOBS.contains(job))
                .all(|(job, value)| *value
                    == if *job == "portable-evidence" {
                        selected
                    } else {
                        "false"
                    }));
        }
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
            let outputs =
                select(paths, args.manual, args.research_job.as_deref(), args.draft).unwrap();
            assert_eq!(
                outputs
                    .iter()
                    .filter(|(name, value)| RESEARCH_JOBS.contains(name) && *value == "true")
                    .collect::<Vec<_>>(),
                [&(job, "true")]
            );
        }
        let all = request("workflow_dispatch", "all").unwrap();
        assert!(
            select(paths, all.manual, all.research_job.as_deref(), all.draft)
                .unwrap()
                .iter()
                .filter(|(name, _)| RESEARCH_JOBS.contains(name))
                .all(|(_, value)| *value == "true")
        );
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
        let paths = b"scripts/apple/check_style_tone_response.py scripts/ci/product-plan.json ";
        let full = select(paths, false, None, false).unwrap();
        let draft = select(paths, pr.manual, pr.research_job.as_deref(), pr.draft).unwrap();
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
}
