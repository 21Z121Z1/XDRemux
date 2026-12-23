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

const PACKAGING_FILES: [&[u8]; 6] = [
    b"Cargo.toml",
    b"Cargo.lock",
    b"Package.swift",
    b"tests/test_macos_distribution.py",
    b"tests/test_cross_platform_distribution.py",
    b".github/workflows/rust-cli-core.yml",
];
const PACKAGING_PREFIXES: [&[u8]; 2] =
    [b"scripts/distribution/", b".github/actions/setup-rust-ci/"];
const NATIVE_EXACT_FILES: [&[u8]; 3] = [b"Package.swift", b"Cargo.toml", b"Cargo.lock"];
const NATIVE_PREFIXES: [&[u8]; 4] = [b"Sources/", b"scripts/apple/", b".github/", b"scripts/ci/"];
const NATIVE_BASENAME_PREFIXES: [&[u8]; 3] = [b"apple_", b"live_styles", b"style_reconstruction"];

#[derive(Debug)]
enum Error {
    Input(String),
    Operation(String),
}

struct Request {
    base: String,
    head: String,
    manual: bool,
    push: bool,
    draft: bool,
    research_job: Option<String>,
}

fn parse_bool(value: &str) -> Result<bool, Error> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(Error::Input(format!(
            "expected true or false for --draft, got {value}"
        ))),
    }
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
    let (manual, push) = match event.as_str() {
        "workflow_dispatch" | "schedule" => (true, false),
        "push" => (false, true),
        "pull_request" => (false, false),
        _ => return Err(Error::Input(format!("unsupported event {event}"))),
    };
    let draft = draft
        .as_deref()
        .map(parse_bool)
        .transpose()?
        .unwrap_or(false);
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
    Ok(Request {
        base: required("--base", base)?,
        head: required("--head", head)?,
        manual,
        push,
        draft,
        research_job: research_job.filter(|job| job != "all"),
    })
}

fn git(directory: &Path, args: &[&str]) -> Result<Vec<u8>, Error> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .map_err(|error| Error::Operation(format!("git failed to start: {error}")))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Operation(message.trim().to_owned()));
    }
    Ok(output.stdout)
}

fn repository_root() -> Result<PathBuf, Error> {
    let output = git(Path::new("."), &["rev-parse", "--show-toplevel"])?;
    let text = std::str::from_utf8(&output)
        .map_err(|_| Error::Operation("repository root is not valid UTF-8".into()))?;
    Ok(PathBuf::from(text.trim_end_matches(['\r', '\n'])))
}

fn resolve_commit(directory: &Path, revision: &str) -> Result<String, Error> {
    if revision.is_empty() || revision.starts_with('-') {
        return Err(Error::Input(format!("invalid revision: {revision}")));
    }
    let output = git(
        directory,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    let text = std::str::from_utf8(&output)
        .map_err(|_| Error::Operation("resolved commit is not valid UTF-8".into()))?;
    Ok(text.trim().to_owned())
}

fn glob_matches(pattern: &[u8], path: &[u8]) -> bool {
    let (mut pattern_index, mut path_index) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while path_index < path.len() {
        if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
                pattern_index += 1;
            }
            if pattern_index == pattern.len() {
                return true;
            }
            star = Some((pattern_index, path_index));
        } else if pattern_index < pattern.len() && pattern[pattern_index] == path[path_index] {
            pattern_index += 1;
            path_index += 1;
        } else {
            let Some((resume_pattern, consumed_path)) = star else {
                return false;
            };
            pattern_index = resume_pattern;
            path_index = consumed_path + 1;
            star = Some((pattern_index, path_index));
        }
    }
    pattern[pattern_index..].iter().all(|byte| *byte == b'*')
}

fn is_apple_only_path(path: &[u8]) -> bool {
    path == b"Package.swift" || path.starts_with(b"Sources/") || path.starts_with(b"scripts/apple/")
}

fn touches_packaging_or_deps(path: &[u8]) -> bool {
    PACKAGING_FILES.contains(&path)
        || PACKAGING_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

fn needs_native_product(path: &[u8]) -> bool {
    if NATIVE_EXACT_FILES.contains(&path)
        || NATIVE_PREFIXES
            .iter()
            .any(|prefix| path.starts_with(prefix))
    {
        return true;
    }
    let name = path.rsplit(|byte| *byte == b'/').next().unwrap_or(path);
    NATIVE_BASENAME_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn select(
    diff: &[u8],
    manual: bool,
    push: bool,
    draft: bool,
    research_job: Option<&str>,
) -> Result<Vec<(&'static str, &'static str)>, Error> {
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
    let has_code = !paths.is_empty() && !pvt_only;
    let apple_only = !paths.is_empty() && paths.iter().all(|path| is_apple_only_path(path));
    let touches_packaging = paths.iter().any(|path| touches_packaging_or_deps(path));
    let needs_native = manual
        || (has_code && !draft && (push || paths.iter().any(|path| needs_native_product(path))));
    let (plan, runner) = if needs_native {
        ("product", "xcode-27")
    } else if pvt_only {
        ("pvt", "ubuntu-latest")
    } else if has_code {
        ("portable", "ubuntu-latest")
    } else {
        ("documentation", "ubuntu-latest")
    };
    let product = plan == "product";
    let packaging = manual || (has_code && !draft && (push || touches_packaging));
    let portable = manual || (!draft && !apple_only && (push || touches_packaging));
    let portable_ubuntu = !manual && !draft && !portable && !apple_only && product;
    let boolean = |value| if value { "true" } else { "false" };
    let mut outputs = vec![
        ("runner", runner),
        ("plan", plan),
        ("product", boolean(product)),
        ("portable", boolean(portable)),
        ("portable_ubuntu", boolean(portable_ubuntu)),
        ("packaging", boolean(packaging)),
    ];
    outputs.extend(
        RESEARCH_JOBS
            .into_iter()
            .zip(selected)
            .map(|(job, matched)| {
                (
                    job,
                    boolean(research_job.map_or(
                        manual || (!draft && matched && !(pvt_only && job == "portable-evidence")),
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
        request.push,
        request.draft,
        request.research_job.as_deref(),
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
            let outputs = select(files, false, false, false, None).expect("rules must be valid");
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
    fn draft_and_non_apple_prs_use_portable_plan_without_packaging() {
        let portable_files = b"crates/xdremux-runtime/src/live_photo_package.rs\0";
        let outputs = select(portable_files, false, false, false, None).unwrap();
        assert_eq!(outputs[0], ("runner", "ubuntu-latest"));
        assert_eq!(outputs[1], ("plan", "portable"));
        assert_eq!(outputs[2], ("product", "false"));
        assert_eq!(outputs[3], ("portable", "false"));
        assert_eq!(outputs[4], ("portable_ubuntu", "false"));
        assert_eq!(outputs[5], ("packaging", "false"));

        let native_files = b"crates/xdremux-runtime/src/apple_live_styles.rs\0";
        let draft = select(native_files, false, false, true, None).unwrap();
        assert_eq!(draft[0], ("runner", "ubuntu-latest"));
        assert_eq!(draft[1], ("plan", "portable"));
        assert_eq!(draft[5], ("packaging", "false"));

        let ready = select(native_files, false, false, false, None).unwrap();
        assert_eq!(ready[0], ("runner", "xcode-27"));
        assert_eq!(ready[1], ("plan", "product"));
        assert_eq!(ready[3], ("portable", "false"));
        assert_eq!(ready[4], ("portable_ubuntu", "true"));
        assert_eq!(ready[5], ("packaging", "false"));

        let push = select(portable_files, false, true, false, None).unwrap();
        assert_eq!(push[0], ("runner", "xcode-27"));
        assert_eq!(push[1], ("plan", "product"));
        assert_eq!(push[3], ("portable", "true"));
        assert_eq!(push[5], ("packaging", "true"));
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
                args.push,
                args.draft,
                args.research_job.as_deref(),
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
            all.push,
            all.draft,
            all.research_job.as_deref()
        )
        .unwrap()
        .iter()
        .filter(|(name, _)| RESEARCH_JOBS.contains(name))
        .all(|(_, value)| *value == "true"));
        assert!(request("workflow_dispatch", "unknown-job").is_err());
        assert!(request("pull_request", "pvt-native-import").is_err());
    }
}
