//! Check canonical fixtures or compare two independently built CLI revisions.
//! Live Photo pairs must validate before byte comparison masks the generated
//! identifier and metadata-track clock. Native Apple rendering is a separate check.
use std::collections::BTreeSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn max_parallel_workers() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
}

fn run_parallel_ordered<T, R, F>(items: &[T], work: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(usize, &T) -> R + Sync,
{
    let workers = max_parallel_workers().min(items.len().max(1));
    let next = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<R>>> = (0..items.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    thread::scope(|scope| {
        for _ in 0..workers {
            let next = &next;
            let results = &results;
            let work = &work;
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= items.len() {
                    break;
                }
                let value = work(idx, &items[idx]);
                *results[idx].lock().unwrap() = Some(value);
            });
        }
    });
    results
        .into_iter()
        .map(|slot| slot.into_inner().unwrap().expect("parallel slot populated"))
        .collect()
}

use serde_json::Value;
use xdremux_format::isobmff::{parse_boxes, parse_meta_box, BoxHeader};
use xdremux_format::{exif_makernote, heif_exif_tiff};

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

fn sibling_dev_cli(cli: &Path) -> Option<PathBuf> {
    let suffix = cli.extension().and_then(|ext| ext.to_str());
    let name = match suffix {
        Some(ext) if !ext.is_empty() => format!("xdremux-dev.{ext}"),
        _ => "xdremux-dev".to_owned(),
    };
    let dev = cli.with_file_name(name);
    dev.is_file().then_some(dev)
}

fn dev_cli_or_self(cli: &Path) -> PathBuf {
    sibling_dev_cli(cli).unwrap_or_else(|| cli.to_path_buf())
}

fn uses_unified_cli(cli: &Path) -> bool {
    sibling_dev_cli(cli).is_some()
}

fn inspect_fixtures(base: Option<&Path>, head: &Path, root: &Path) {
    let mut fixtures = Vec::new();
    collect_heic(&root.join("fixtures/proxdr"), &mut fixtures);
    fixtures.sort();
    assert_eq!(fixtures.len(), 14, "expected 14 ProXDR fixtures");
    let head_dev = dev_cli_or_self(head);
    let base_dev = base.map(dev_cli_or_self);
    let records = run_parallel_ordered(&fixtures, |_, path| {
        let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
        let args = ["inspect", relative, "--json"];
        let candidate = success(&head_dev, root, &args);
        if let Some(base_dev) = base_dev.as_deref() {
            let reference = success(base_dev, root, &args);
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
        serde_json::from_slice::<Value>(&candidate.stdout)
            .unwrap_or_else(|error| panic!("{relative} inspection: {error}"))
    });
    validate_inspections(&records).unwrap_or_else(|error| panic!("{error}"));
    println!("{}", serde_json::to_string_pretty(&records).unwrap());
}

fn convert_args(cli: &Path, input: &str, destination: &str, oppo: bool) -> Vec<String> {
    if uses_unified_cli(cli) {
        let mut args = vec![
            "convert".to_owned(),
            input.to_owned(),
            "-o".to_owned(),
            destination.to_owned(),
        ];
        if oppo {
            args.extend(["--target".to_owned(), "oppo".to_owned()]);
        }
        args
    } else {
        let mut args = vec![
            "convert".to_owned(),
            "--input".to_owned(),
            input.to_owned(),
            "--output".to_owned(),
            destination.to_owned(),
        ];
        if oppo {
            args.push("--oppo-compatible".to_owned());
        }
        args
    }
}

fn compare_conversion(
    base: &Path,
    head: &Path,
    root: &Path,
    input: &str,
    output: &Path,
    oppo: bool,
    validation: &[&str],
) {
    let source = fs::read(root.join(input)).unwrap();
    let destination = output.to_str().expect("UTF-8 runner output path");
    let base_args_owned = convert_args(base, input, destination, oppo);
    let base_args: Vec<&str> = base_args_owned.iter().map(String::as_str).collect();
    let head_args_owned = convert_args(head, input, destination, oppo);
    let head_args: Vec<&str> = head_args_owned.iter().map(String::as_str).collect();
    let mut validate = vec!["validate", destination, "--json"];
    validate.extend_from_slice(validation);
    let base_dev = dev_cli_or_self(base);
    let head_dev = dev_cli_or_self(head);

    success(base, root, &base_args);
    let expected = fs::read(output).unwrap();
    assert!(!expected.is_empty());
    let reference = success(&base_dev, root, &validate);
    fs::remove_file(output).unwrap();

    success(head, root, &head_args);
    let actual = fs::read(output).unwrap();
    let candidate = success(&head_dev, root, &validate);
    same_bytes("validation stdout", &reference.stdout, &candidate.stdout);
    same_bytes("validation stderr", &reference.stderr, &candidate.stderr);
    same_bytes(&format!("{input} oppo={oppo}"), &expected, &actual);
    same_bytes(
        "source media",
        &source,
        &fs::read(root.join(input)).unwrap(),
    );
    fs::remove_file(output).unwrap();
    println!("Equivalent: {input} oppo={oppo}");
}

fn unique_bytes(haystack: &[u8], needle: &[u8]) -> usize {
    assert!(!needle.is_empty());
    let mut matches = haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(|(index, bytes)| (bytes == needle).then_some(index));
    let offset = matches.next().expect("missing parsed metadata value");
    assert!(matches.next().is_none(), "ambiguous parsed metadata value");
    offset
}

fn one_box<'a>(boxes: &'a [BoxHeader], kind: &[u8; 4]) -> &'a BoxHeader {
    let mut matches = boxes.iter().filter(|entry| entry.kind.as_bytes() == kind);
    let header = matches.next().expect("missing metadata box");
    assert!(matches.next().is_none(), "duplicate metadata box");
    header
}

fn mask_value(bytes: &mut [u8], range: Range<usize>, identifier: &[u8]) {
    assert_eq!(&bytes[range.clone()], identifier);
    bytes[range].fill(0);
}

fn maker_identifier_range(note: &[u8], identifier: &[u8]) -> Range<usize> {
    assert!(note.starts_with(b"Apple iOS\0\0\x01MM"));
    let count = usize::from(u16::from_be_bytes(note[14..16].try_into().unwrap()));
    let ifd_end = 16 + 12 * count + 4;
    assert!(ifd_end <= note.len());
    let mut found = None;
    for entry in note[16..ifd_end - 4].as_chunks::<12>().0 {
        if u16::from_be_bytes(entry[..2].try_into().unwrap()) != 17 {
            continue;
        }
        assert!(found.is_none(), "duplicate pairing tag");
        assert_eq!(u16::from_be_bytes(entry[2..4].try_into().unwrap()), 2);
        let length = u32::from_be_bytes(entry[4..8].try_into().unwrap()) as usize;
        let start = u32::from_be_bytes(entry[8..12].try_into().unwrap()) as usize;
        assert_eq!(length, identifier.len() + 1);
        let end = start.checked_add(length).unwrap();
        assert!(start >= ifd_end && end <= note.len());
        assert_eq!(&note[start..end - 1], identifier);
        assert_eq!(note[end - 1], 0);
        found = Some(start..end - 1);
    }
    found.expect("missing Apple pairing tag")
}

fn mask_still_identifier(still: &mut [u8], identifier: &[u8]) {
    let top = parse_boxes(still, 0..still.len()).unwrap();
    let meta = parse_meta_box(still, one_box(&top, b"meta")).unwrap();
    let mut exif = meta.iinf.entries.iter().filter(|item| {
        item.item_type
            .is_some_and(|kind| kind.as_bytes() == b"Exif")
    });
    let item = exif.next().expect("missing Exif item");
    assert!(exif.next().is_none(), "duplicate Exif item");
    let mut entries = meta
        .iloc
        .entries
        .iter()
        .filter(|entry| entry.item_id == item.item_id);
    let entry = entries.next().expect("missing Exif location");
    assert!(entries.next().is_none(), "duplicate Exif location");
    assert_eq!(entry.construction_method, 0);
    assert_eq!(entry.data_reference_index, 0);
    let [extent] = entry.extents.as_slice() else {
        panic!("expected one file-backed Exif extent");
    };
    assert_eq!(extent.index.unwrap_or(0), 0);
    let start = entry.resolved_extent_offset(extent).unwrap();
    let end = start.checked_add(extent.length).unwrap();
    for other in &meta.iloc.entries {
        if other.item_id == item.item_id || other.construction_method != 0 {
            continue;
        }
        for extent in &other.extents {
            let left = other.resolved_extent_offset(extent).unwrap();
            let right = left.checked_add(extent.length).unwrap();
            assert!(
                extent.length == 0 || left >= end || right <= start,
                "Exif extent aliases another item"
            );
        }
    }
    let range = usize::try_from(start).unwrap()..usize::try_from(end).unwrap();
    assert!(top.iter().any(|header| {
        header.kind.as_bytes() == b"mdat"
            && range.start >= header.data_start
            && range.end <= header.data_end
    }));
    let tiff = heif_exif_tiff(still).unwrap().unwrap();
    let note = exif_makernote(&tiff).unwrap().unwrap();
    let offset = range.start + unique_bytes(&still[range], &tiff) + unique_bytes(&tiff, &note);
    let field = maker_identifier_range(&note, identifier);
    mask_value(still, offset + field.start..offset + field.end, identifier);
}

fn mask_movie_identifier(movie: &mut [u8], identifier: &[u8]) {
    let top = parse_boxes(movie, 0..movie.len()).unwrap();
    let moov = one_box(&top, b"moov");
    let children = parse_boxes(movie, moov.payload_range()).unwrap();
    let meta = one_box(&children, b"meta");
    // QuickTime meta has both ordinary-box and FullBox layouts.
    let metadata = match parse_boxes(movie, meta.payload_range()) {
        Ok(children) if !children.is_empty() => children,
        _ => parse_boxes(movie, meta.data_start + 4..meta.data_end).unwrap(),
    };
    let keys = one_box(&metadata, b"keys");
    let ilst = one_box(&metadata, b"ilst");
    let count = u32::from_be_bytes(
        movie[keys.data_start + 4..keys.data_start + 8]
            .try_into()
            .unwrap(),
    );
    let key_boxes = parse_boxes(movie, keys.data_start + 8..keys.data_end).unwrap();
    assert_eq!(key_boxes.len(), count as usize);
    let mut matching = key_boxes.iter().enumerate().filter(|(_, key)| {
        key.kind.as_bytes() == b"mdta"
            && &movie[key.payload_range()] == b"com.apple.quicktime.content.identifier"
    });
    let (index, _) = matching.next().expect("missing content identifier key");
    assert!(
        matching.next().is_none(),
        "duplicate content identifier key"
    );
    let key = u32::try_from(index + 1).unwrap().to_be_bytes();
    let items = parse_boxes(movie, ilst.payload_range()).unwrap();
    let item = one_box(&items, &key);
    let values = parse_boxes(movie, item.payload_range()).unwrap();
    let value = one_box(&values, b"data");
    assert_eq!(
        &movie[value.data_start..value.data_start + 8],
        &[0, 0, 0, 1, 0, 0, 0, 0]
    );
    mask_value(movie, value.data_start + 8..value.data_end, identifier);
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
        mask_still_identifier(&mut self.members[0], identifier);
        mask_movie_identifier(&mut self.members[1], identifier);
        // metadata.plist is constant and is compared without normalization.
        mask_metadata_track_clock(&mut self.members[1]);
        self
    }
}

fn validate_pair(cli: &Path, root: &Path, package: &Path) -> LivePhotoPackage {
    let dev = dev_cli_or_self(cli);
    let output = success(
        &dev,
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

fn compare_live_photo(base: &Path, head: &Path, root: &Path, directory: &Path, input: &str) {
    let source = fs::read(root.join(input)).unwrap();
    let package = directory.join("pair.pvt");
    let exercise = |cli: &Path| {
        let pkg = package.to_str().unwrap();
        let args: Vec<&str> = if uses_unified_cli(cli) {
            vec!["convert", input, "-o", pkg, "--motion-format", "pvt"]
        } else {
            vec![
                "convert",
                "--input",
                input,
                "--output",
                pkg,
                "--live-photo-output",
                "pvt",
            ]
        };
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
    let base_args_owned = convert_args(
        base,
        input.to_str().unwrap(),
        output.to_str().unwrap(),
        false,
    );
    let base_args: Vec<&str> = base_args_owned.iter().map(String::as_str).collect();
    let a = run(base, root, &base_args);
    assert!(!a.status.success());
    same_bytes("base failed input", malformed, &fs::read(&input).unwrap());
    same_bytes("base failed output", sentinel, &fs::read(&output).unwrap());

    let head_args_owned = convert_args(
        head,
        input.to_str().unwrap(),
        output.to_str().unwrap(),
        false,
    );
    let head_args: Vec<&str> = head_args_owned.iter().map(String::as_str).collect();
    let b = run(head, root, &head_args);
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

    let rep_logs = run_parallel_ordered(&REPRESENTATIVE, |idx, &input| {
        let case_dir = temporary.path().join(format!("rep-{idx}"));
        fs::create_dir_all(&case_dir).unwrap();
        let output = case_dir.join(Path::new(input).file_name().unwrap());
        if let Some(base) = base.as_deref() {
            compare_conversion(base, &head, &root, input, &output, false, &["--semantic"]);
            String::new()
        } else {
            let args_owned = convert_args(&head, input, output.to_str().unwrap(), false);
            let args: Vec<&str> = args_owned.iter().map(String::as_str).collect();
            let result = success(&head, &root, &args);
            let metadata = fs::metadata(&output).unwrap();
            assert!(
                metadata.is_file() && metadata.len() > 0,
                "empty conversion for {input}"
            );
            format!(
                "Convert: {input}\n{}{}output_bytes={}\n",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr),
                metadata.len()
            )
        }
    });
    for log in rep_logs {
        print!("{log}");
    }
    let Some(base) = base else {
        println!("PASS: 14 ProXDR inspections and six representative conversions");
        return;
    };

    let live_inputs = [
        "fixtures/motion-photo/samsung/heif-ultrahdr-01.heic",
        "fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg",
        "fixtures/motion-photo/oppo/coloros15-ultrahdr-01.jpg",
        "fixtures/motion-photo/oppo/coloros16-dualstream-ultrahdr-01.jpg",
        "fixtures/motion-photo/vivo/android-v1-sdr-01.jpg",
        "fixtures/motion-photo/xiaomi/android-v1-ultrahdr-01.jpg",
    ];
    let live_logs = run_parallel_ordered(&live_inputs, |idx, &input| {
        let case_dir = temporary.path().join(format!("live-{idx}"));
        fs::create_dir_all(&case_dir).unwrap();
        compare_live_photo(&base, &head, &root, &case_dir, input);
        format!("Equivalent: {input} Live Photo binding and duplicate publication\n")
    });
    for log in live_logs {
        print!("{log}");
    }

    let oppo_inputs = [REPRESENTATIVE[0], REPRESENTATIVE[3]];
    run_parallel_ordered(&oppo_inputs, |idx, &input| {
        let case_dir = temporary.path().join(format!("oppo-{idx}"));
        fs::create_dir_all(&case_dir).unwrap();
        let output = case_dir.join("output.heic");
        compare_conversion(&base, &head, &root, input, &output, true, &[]);
    });
    let fail_dir = temporary.path().join("failure");
    fs::create_dir_all(&fail_dir).unwrap();
    compare_failure(&base, &head, &root, &fail_dir);
    println!("PASS: 14 inspections, 8 still conversions, six Live Photo cases, and failed-publication equivalence");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maker_note_mask_only_targets_the_active_pairing_tag() {
        let id = b"01234567-89AB-4CDE-8FAB-0123456789AB";
        let mut note = b"Apple iOS\0\0\x01MM".to_vec();
        note.extend_from_slice(&1_u16.to_be_bytes());
        note.extend_from_slice(&17_u16.to_be_bytes());
        note.extend_from_slice(&2_u16.to_be_bytes());
        note.extend_from_slice(&37_u32.to_be_bytes());
        note.extend_from_slice(&32_u32.to_be_bytes());
        note.extend_from_slice(&0_u32.to_be_bytes());
        note.extend_from_slice(id);
        note.push(0);
        note.extend_from_slice(id);
        let field = maker_identifier_range(&note, id);
        assert_eq!(field, 32..68);
        mask_value(&mut note, field, id);
        assert_eq!(&note[32..69], &[0; 37]);
        assert_eq!(&note[69..], id);
    }

    #[test]
    fn movie_mask_does_not_touch_matching_media_payload() {
        use xdremux_format::{isobmff::make_box, FourCC};

        let box_bytes = |kind, payload: &[u8]| make_box(FourCC::new(kind), payload).unwrap();
        let id = b"01234567-89AB-4CDE-8FAB-0123456789AB";
        let key = box_bytes(*b"mdta", b"com.apple.quicktime.content.identifier");
        let keys = box_bytes(
            *b"keys",
            &[&[0, 0, 0, 0, 0, 0, 0, 1], key.as_slice()].concat(),
        );
        let value = box_bytes(
            *b"data",
            &[&[0, 0, 0, 1, 0, 0, 0, 0], id.as_slice()].concat(),
        );
        let item = box_bytes(1_u32.to_be_bytes(), &value);
        let ilst = box_bytes(*b"ilst", &item);
        let meta = box_bytes(*b"meta", &[keys, ilst].concat());
        let moov = box_bytes(*b"moov", &meta);
        let mdat = box_bytes(*b"mdat", id);
        let mut movie = [mdat.clone(), moov].concat();
        mask_movie_identifier(&mut movie, id);
        assert_eq!(&movie[..mdat.len()], &mdat);
        assert!(movie[mdat.len()..]
            .windows(id.len())
            .all(|bytes| bytes != id));
    }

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
