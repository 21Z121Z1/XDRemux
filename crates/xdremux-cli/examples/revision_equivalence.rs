//! Check canonical fixtures or compare two independently built CLI revisions.
//! Live Photo pairs must validate before byte comparison masks the generated
//! identifier and metadata-track clock. Native Apple rendering is a separate check.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use xdremux_format::isobmff::{parse_boxes, BoxHeader};

const REPRESENTATIVE: [&str; 6] = [
    "fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic",
    "fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-01.heic",
    "fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-xpan-01.heic",
    "fixtures/proxdr/oppo/find-x9-ultra/uhdr-hr-01.heic",
    "fixtures/proxdr/oppo/find-x9-ultra/uhdr-master-v2-01.heic",
    "fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic",
];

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
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            collect_heic(&path, paths);
        } else if kind.is_file() && entry.file_name().as_encoded_bytes().ends_with(b".heic") {
            paths.push(path);
        }
    }
}

fn validate_inspections(records: &[Value]) -> Result<(), String> {
    let mut modes = BTreeSet::new();
    for record in records {
        if record["schema_version"] != 1 || record["kind"] != "pro-xdr" {
            return Err(format!("not routed as schema-v1 ProXDR: {record}"));
        }
        if !record["input"]
            .as_str()
            .is_some_and(|input| input.starts_with("fixtures/proxdr/"))
        {
            return Err(format!(
                "unexpected inspection input path: {}",
                record["input"]
            ));
        }
        if !record["gain_map_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0)
        {
            return Err(format!("empty private Gain Map in {}", record["input"]));
        }
        modes.insert(record["hdr_mode"].as_str());
    }
    if modes != BTreeSet::from([Some("lhdr"), Some("uhdr")]) {
        return Err(format!("expected LHDR and UHDR coverage, got {modes:?}"));
    }
    Ok(())
}

fn inspect_fixtures(base: Option<&Path>, head: &Path, root: &Path) {
    let mut fixtures = Vec::new();
    collect_heic(&root.join("fixtures/proxdr"), &mut fixtures);
    fixtures.sort();
    assert_eq!(fixtures.len(), 14, "expected 14 ProXDR fixtures");
    let mut records = Vec::with_capacity(fixtures.len());
    for path in fixtures {
        let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
        let args = ["inspect", relative, "--json"];
        let candidate = success(head, root, &args);
        if let Some(base) = base {
            let reference = success(base, root, &args);
            same_bytes(
                &format!("{relative} inspection stdout"),
                &reference.stdout,
                &candidate.stdout,
            );
            same_bytes(
                &format!("{relative} inspection stderr"),
                &reference.stderr,
                &candidate.stderr,
            );
        }
        let record: Value = serde_json::from_slice(&candidate.stdout)
            .unwrap_or_else(|error| panic!("{relative} inspection: {error}"));
        records.push(record);
    }
    validate_inspections(&records).unwrap_or_else(|error| panic!("{error}"));
    println!("{}", serde_json::to_string_pretty(&records).unwrap());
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

fn mask_identifier(bytes: &mut [u8], identifier: &[u8]) {
    let mut offset = 0;
    while let Some(index) = bytes[offset..]
        .windows(identifier.len())
        .position(|window| window == identifier)
    {
        offset += index;
        bytes[offset..offset + identifier.len()].fill(0);
        offset += identifier.len();
    }
}

// The writer initializes the appended Apple metadata track from the current
// clock. Keep timestamps on the source video/audio tracks in the comparison.
fn mask_metadata_track_clock(movie: &mut [u8]) {
    let require_box = |children: &[BoxHeader], kind: &[u8; 4]| {
        children
            .iter()
            .find(|entry| entry.kind.as_bytes() == kind)
            .unwrap()
            .clone()
    };
    let top = parse_boxes(movie, 0..movie.len()).unwrap();
    let moov = require_box(&top, b"moov");
    let tracks = parse_boxes(movie, moov.payload_range()).unwrap();
    let mut generated_track = None;
    for track in tracks
        .iter()
        .filter(|entry| entry.kind.as_bytes() == b"trak")
    {
        let children = parse_boxes(movie, track.payload_range()).unwrap();
        let media = require_box(&children, b"mdia");
        let media_children = parse_boxes(movie, media.payload_range()).unwrap();
        let handler = require_box(&media_children, b"hdlr");
        if movie[handler.payload_range()].get(4..16) == Some(b"mhlrmetaappl") {
            assert!(
                generated_track.is_none(),
                "expected one Apple metadata track"
            );
            generated_track = Some((
                require_box(&children, b"tkhd"),
                require_box(&media_children, b"mdhd"),
            ));
        }
    }
    let (track_header, media_header) = generated_track.expect("missing Apple metadata track");
    let mut track_time = None;
    for header in [track_header, media_header] {
        let payload = &mut movie[header.payload_range()];
        assert_eq!(payload[0], 0, "expected a version-zero timestamp");
        let created = u32::from_be_bytes(payload[4..8].try_into().unwrap());
        let modified = u32::from_be_bytes(payload[8..12].try_into().unwrap());
        assert!(created > 2_082_844_800 && created == modified);
        assert_eq!(*track_time.get_or_insert(created), created);
        payload[4..12].fill(0);
    }
}

#[derive(Debug, PartialEq)]
struct LivePhotoPackage {
    report: Value,
    members: [Vec<u8>; 3],
}

impl LivePhotoPackage {
    fn without_generated_fields(mut self) -> Self {
        let value = &mut self.report["details"]["value"];
        let identifier = value
            .as_object_mut()
            .unwrap()
            .remove("content_identifier")
            .unwrap();
        let identifier = identifier.as_str().unwrap().as_bytes();
        for member in &mut self.members {
            mask_identifier(member, identifier);
        }
        mask_metadata_track_clock(&mut self.members[1]);
        self
    }
}

fn validate_pair(cli: &Path, root: &Path, package: &Path) -> LivePhotoPackage {
    let output = success(
        cli,
        root,
        &["validate", package.to_str().unwrap(), "--json"],
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["valid"], true);
    assert_eq!(report["kind"], "live-photo");
    let identifier = report["details"]["value"]["content_identifier"]
        .as_str()
        .unwrap();
    assert_eq!(identifier.len(), 36);
    assert!(identifier.bytes().enumerate().all(|(index, byte)| {
        if [8, 13, 18, 23].contains(&index) {
            byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    }));
    let members = ["pair.heic", "pair.mov", "metadata.plist"]
        .map(|name| fs::read(package.join(name)).unwrap());
    assert_eq!(fs::read_dir(package).unwrap().count(), members.len());
    assert!(members.iter().all(|bytes| !bytes.is_empty()));
    LivePhotoPackage { report, members }
}

fn compare_live_photo(base: &Path, head: &Path, root: &Path, directory: &Path) {
    let input = "fixtures/motion-photo/samsung/heif-ultrahdr-01.heic";
    let source = fs::read(root.join(input)).unwrap();
    let package = directory.join("pair.pvt");
    let args = [
        "convert",
        "--input",
        input,
        "--output",
        package.to_str().unwrap(),
        "--live-photo-output",
        "pvt",
    ];
    let exercise = |cli: &Path| {
        success(cli, root, &args);
        let before = validate_pair(cli, root, &package);
        let failure = run(cli, root, &args);
        assert!(!failure.status.success());
        let after = validate_pair(cli, root, &package);
        assert_eq!(before.report, after.report);
        for (a, b) in before.members.iter().zip(&after.members) {
            same_bytes("existing package member", a, b);
        }
        same_bytes(
            "Live Photo source media",
            &source,
            &fs::read(root.join(input)).unwrap(),
        );
        fs::remove_dir_all(&package).unwrap();
        (before, failure)
    };

    let (base_pair, base_failure) = exercise(base);
    let (head_pair, head_failure) = exercise(head);
    let base_pair = base_pair.without_generated_fields();
    let head_pair = head_pair.without_generated_fields();
    assert_eq!(base_pair.report, head_pair.report);
    for (a, b) in base_pair.members.iter().zip(&head_pair.members) {
        same_bytes("Live Photo package member", a, b);
    }
    assert_eq!(base_failure.status.code(), head_failure.status.code());
    same_bytes(
        "duplicate Live Photo stdout",
        &base_failure.stdout,
        &head_failure.stdout,
    );
    same_bytes(
        "duplicate Live Photo stderr",
        &base_failure.stderr,
        &head_failure.stderr,
    );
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
    let (base, head) = match arguments.as_slice() {
        [mode, head] if mode == "--check-only" => (None, head),
        [base, head] => (
            Some(fs::canonicalize(base).expect("baseline executable")),
            head,
        ),
        _ => panic!("usage: revision_equivalence [--check-only | BASELINE] CANDIDATE"),
    };
    let head = fs::canonicalize(head).expect("candidate executable");
    assert_ne!(
        base.as_deref(),
        Some(head.as_path()),
        "comparison requires independent executables"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temporary = tempfile::tempdir().unwrap();
    inspect_fixtures(base.as_deref(), &head, &root);

    for input in REPRESENTATIVE {
        let output = temporary.path().join(Path::new(input).file_name().unwrap());
        if let Some(base) = base.as_deref() {
            compare_conversion(base, &head, &root, input, &output, &[], &["--semantic"]);
        } else {
            println!("Convert: {input}");
            let result = success(
                &head,
                &root,
                &[
                    "convert",
                    "--input",
                    input,
                    "--output",
                    output.to_str().unwrap(),
                ],
            );
            print!("{}", String::from_utf8_lossy(&result.stdout));
            eprint!("{}", String::from_utf8_lossy(&result.stderr));
            let metadata = fs::metadata(output).unwrap();
            assert!(
                metadata.is_file() && metadata.len() > 0,
                "empty conversion for {input}"
            );
            println!("output_bytes={}", metadata.len());
        }
    }
    let Some(base) = base else {
        println!("PASS: 14 ProXDR inspections and six representative conversions");
        return;
    };

    compare_live_photo(&base, &head, &root, temporary.path());
    println!("Equivalent: Live Photo pair binding and duplicate publication");

    let output = temporary.path().join("output.heic");
    for input in [REPRESENTATIVE[0], REPRESENTATIVE[3]] {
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
    println!("PASS: 14 inspections, 12 still conversions, Live Photo binding, and failed-publication equivalence");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_inspection_requires_proxdr_schema_and_both_hdr_modes() {
        let lhdr = json!({
            "schema_version": 1,
            "kind": "pro-xdr",
            "input": "fixtures/proxdr/sample.heic",
            "gain_map_bytes": 12,
            "hdr_mode": "lhdr",
        });
        let mut uhdr = lhdr.clone();
        uhdr["hdr_mode"] = json!("uhdr");
        assert!(validate_inspections(&[lhdr.clone(), uhdr.clone()]).is_ok());

        for (field, value) in [
            ("schema_version", json!(2)),
            ("kind", json!("unknown")),
            ("input", json!("other/sample.heic")),
            ("gain_map_bytes", json!(0)),
            ("hdr_mode", json!("lhdr")),
            ("hdr_mode", Value::Null),
        ] {
            let mut invalid = uhdr.clone();
            invalid[field] = value;
            assert!(
                validate_inspections(&[lhdr.clone(), invalid]).is_err(),
                "accepted invalid {field}"
            );
        }
    }
}
