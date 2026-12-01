//! Compare two independently built CLI revisions on the same runner and inputs.
//! Only deterministic still-image outputs are compared byte-for-byte; this does
//! not establish equivalence of native Apple rendering or generated Live Photo IDs.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(cli: &Path, root: &Path, arguments: &[&str]) -> Output {
    Command::new(cli)
        .current_dir(root)
        .args(arguments)
        .output()
        .unwrap_or_else(|error| panic!("{} {arguments:?}: {error}", cli.display()))
}

fn success(cli: &Path, root: &Path, arguments: &[&str]) -> Output {
    let output = run(cli, root, arguments);
    assert!(
        output.status.success(),
        "{} {arguments:?}: {}",
        cli.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn same_bytes(label: &str, expected: &[u8], actual: &[u8]) {
    let first = expected.iter().zip(actual).position(|(a, b)| a != b);
    assert!(
        first.is_none() && expected.len() == actual.len(),
        "{label}: first differing byte {first:?}; base {} bytes, candidate {} bytes",
        expected.len(),
        actual.len()
    );
}

fn collect_heic(directory: &Path, paths: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            collect_heic(&path, paths);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "heic")
        {
            paths.push(path);
        }
    }
}

fn compare_command(base: &Path, head: &Path, root: &Path, arguments: &[&str]) {
    let a = success(base, root, arguments);
    let b = success(head, root, arguments);
    same_bytes(&format!("{arguments:?} stdout"), &a.stdout, &b.stdout);
    same_bytes(&format!("{arguments:?} stderr"), &a.stderr, &b.stderr);
}

fn compare_conversion(
    base: &Path,
    head: &Path,
    root: &Path,
    input: &str,
    output: &Path,
    options: &[&str],
    validation: &[&str],
) {
    let source = fs::read(root.join(input)).unwrap();
    let destination = output.to_str().expect("UTF-8 runner output path");
    let mut args = vec!["convert", "--input", input, "--output", destination];
    args.extend_from_slice(options);
    let mut validate = vec!["validate", destination, "--json"];
    validate.extend_from_slice(validation);
    success(base, root, &args);
    let expected = fs::read(output).unwrap();
    assert!(!expected.is_empty());
    let reference = success(base, root, &validate);
    fs::remove_file(output).unwrap();

    success(head, root, &args);
    let actual = fs::read(output).unwrap();
    let candidate = success(head, root, &validate);
    same_bytes("validation stdout", &reference.stdout, &candidate.stdout);
    same_bytes("validation stderr", &reference.stderr, &candidate.stderr);
    same_bytes(&format!("{input} {options:?}"), &expected, &actual);
    same_bytes(
        "source media",
        &source,
        &fs::read(root.join(input)).unwrap(),
    );
    fs::remove_file(output).unwrap();
    println!("Equivalent: {input} {options:?}");
}

fn compare_failure(base: &Path, head: &Path, root: &Path, directory: &Path) {
    let input = directory.join("invalid.heic");
    let output = directory.join("existing.heic");
    let malformed = b"not a media file";
    let sentinel = b"previously published output";
    fs::write(&input, malformed).unwrap();
    fs::write(&output, sentinel).unwrap();
    let arguments = [
        "convert",
        "--input",
        input.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ];
    let a = run(base, root, &arguments);
    assert!(!a.status.success());
    same_bytes("base failed input", malformed, &fs::read(&input).unwrap());
    same_bytes("base failed output", sentinel, &fs::read(&output).unwrap());

    let b = run(head, root, &arguments);
    assert_eq!(a.status.code(), b.status.code());
    same_bytes("failure stdout", &a.stdout, &b.stdout);
    same_bytes("failure stderr", &a.stderr, &b.stderr);
    same_bytes(
        "candidate failed input",
        malformed,
        &fs::read(input).unwrap(),
    );
    same_bytes(
        "candidate failed output",
        sentinel,
        &fs::read(output).unwrap(),
    );
}

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    assert_eq!(
        arguments.len(),
        2,
        "expected baseline and candidate CLI paths"
    );
    let base = fs::canonicalize(&arguments[0]).unwrap();
    let head = fs::canonicalize(&arguments[1]).unwrap();
    assert_ne!(base, head, "comparison requires independent executables");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temporary = tempfile::tempdir().unwrap();
    let output = temporary.path().join("output.heic");

    let mut fixtures = Vec::new();
    collect_heic(&root.join("fixtures/proxdr"), &mut fixtures);
    fixtures.sort();
    assert_eq!(fixtures.len(), 14);
    for path in fixtures {
        let relative = path.strip_prefix(&root).unwrap().to_str().unwrap();
        compare_command(&base, &head, &root, &["inspect", relative, "--json"]);
    }

    let representative = [
        "fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic",
        "fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-01.heic",
        "fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-xpan-01.heic",
        "fixtures/proxdr/oppo/find-x9-ultra/uhdr-hr-01.heic",
        "fixtures/proxdr/oppo/find-x9-ultra/uhdr-master-v2-01.heic",
        "fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic",
    ];
    for input in representative {
        compare_conversion(&base, &head, &root, input, &output, &[], &["--semantic"]);
    }
    for input in [representative[0], representative[3]] {
        for profile in ["bt2020-pq", "bt2020-hlg"] {
            compare_conversion(
                &base,
                &head,
                &root,
                input,
                &output,
                &["--hdr-profile", profile],
                &["--hdr-profile", profile, "--decode-hdr"],
            );
        }
        compare_conversion(
            &base,
            &head,
            &root,
            input,
            &output,
            &["--oppo-compatible"],
            &[],
        );
    }
    compare_failure(&base, &head, &root, temporary.path());
    println!("PASS: 14 inspections, 12 still conversions, and failed-publication equivalence");
}
