use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use xdremux_motion_photo::{Input, MotionPhoto, ParseOptions, TargetProfile, WritePolicy};

fn run_with_args(mut args: Vec<OsString>) -> (u8, String, String) {
    if args.iter().any(|arg| arg == "--target")
        && !args.iter().any(|arg| arg == "--yes" || arg == "-y")
    {
        args.push("--yes".into());
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = xdremux_cli::run_from(args, &mut stdout, &mut stderr);
    (
        status,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

fn fixture(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/motion-photo")
        .join(relative)
}

fn run(input: &Path, output: &Path, format: &str) -> (u8, String, String) {
    let args = vec![
        OsString::from("convert"),
        input.as_os_str().to_os_string(),
        OsString::from("-o"),
        output.as_os_str().to_os_string(),
        OsString::from("--motion-format"),
        OsString::from(format),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = xdremux_cli::run_from(args, &mut stdout, &mut stderr);
    (
        status,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

fn assert_conversion(relative: &str, format: &str, extension: &str) {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture(relative);
    let output = dir.path().join(format!("captureMP.{extension}"));
    let (status, stdout, stderr) = run(&input, &output, format);
    assert_eq!(status, 0, "{relative}: {stderr}");
    assert!(stderr.is_empty());
    assert!(stdout.contains(&output.display().to_string()));
    assert!(output.is_file());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

    let source = fs::read(input).unwrap();
    let encoded = fs::read(output).unwrap();
    let before =
        MotionPhoto::parse(Input::SingleFile(&source), ParseOptions::compatible()).unwrap();
    let after = MotionPhoto::parse(Input::SingleFile(&encoded), ParseOptions::strict()).unwrap();
    after.validate().unwrap();
    assert_eq!(
        before.motion_video_bytes().unwrap(),
        after.motion_video_bytes().unwrap()
    );
    assert_eq!(before.presentation_time(), after.presentation_time());
    let declares_gain_map = |photo: &MotionPhoto<'_>| {
        photo.asset().auxiliary.iter().any(|resource| {
            resource
                .vendor_role
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("GainMap"))
        })
    };
    if declares_gain_map(&before) {
        assert!(
            declares_gain_map(&after),
            "{relative}: Gain Map directory entry was lost"
        );
    }
}

#[test]
fn google_jpeg_output_is_one_strict_motion_photo_with_preserved_video() {
    assert_conversion("vivo/android-v1-sdr-01.jpg", "jpeg", "jpg");
}

#[test]
fn google_jpeg_ultra_hdr_input_preserves_motion_video() {
    assert_conversion("xiaomi/android-v1-ultrahdr-01.jpg", "jpeg", "jpg");
}

#[test]
fn google_heic_output_is_one_strict_motion_photo_with_preserved_video() {
    let dir = tempfile::tempdir().unwrap();
    let original = fs::read(fixture("samsung/heif-ultrahdr-01.heic")).unwrap();
    let original =
        MotionPhoto::parse(Input::SingleFile(&original), ParseOptions::compatible()).unwrap();
    let clean = MotionPhoto::parse(
        Input::Parts {
            still: original.still_bytes().unwrap(),
            movie: original.motion_video_bytes().unwrap(),
            presentation: original.presentation_time(),
        },
        ParseOptions::compatible(),
    )
    .unwrap();
    let files = clean
        .plan(TargetProfile::AndroidHeif, WritePolicy::default())
        .execute()
        .unwrap()
        .files;
    let input = dir.path().join("sourceMP.heic");
    fs::write(&input, &files[0].bytes).unwrap();
    let output = dir.path().join("captureMP.heic");
    let (status, _, stderr) = run(&input, &output, "heic");
    assert_eq!(status, 0, "{stderr}");
    let source = fs::read(input).unwrap();
    let encoded = fs::read(output).unwrap();
    let before = MotionPhoto::parse(Input::SingleFile(&source), ParseOptions::strict()).unwrap();
    let after = MotionPhoto::parse(Input::SingleFile(&encoded), ParseOptions::strict()).unwrap();
    assert_eq!(
        before.motion_video_bytes().unwrap(),
        after.motion_video_bytes().unwrap()
    );
    assert_eq!(before.presentation_time(), after.presentation_time());
    after.validate().unwrap();
}

#[test]
fn samsung_heic_vendor_resources_are_rejected_without_loss() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("captureMP.heic");
    let (status, _, stderr) = run(&fixture("samsung/heif-ultrahdr-01.heic"), &output, "heic");
    assert_eq!(status, 1);
    assert!(
        stderr.contains("target cannot express resource"),
        "{stderr}"
    );
    assert!(!output.exists());
}

#[test]
fn explicit_apple_pair_and_pvt_formats_reuse_existing_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture("samsung/heif-ultrahdr-01.heic");
    let pair = dir.path().join("paired.heic");
    let (status, _, error) = run(&input, &pair, "pair");
    assert_eq!(status, 0, "{error}");
    assert!(pair.is_file());
    assert!(pair.with_extension("mov").is_file());

    let package = dir.path().join("packaged.pvt");
    let (status, _, error) = run(&input, &package, "pvt");
    if cfg!(windows) {
        assert_eq!(status, 1, "{error}");
        assert!(
            error.contains("atomic exclusive PVT directory publication is unavailable"),
            "{error}"
        );
        assert!(!package.exists());
    } else {
        assert_eq!(status, 0, "{error}");
        assert!(package.join("packaged.heic").is_file());
        assert!(package.join("packaged.mov").is_file());
    }
}

#[test]
fn google_output_does_not_replace_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("captureMP.jpg");
    fs::write(&output, b"existing user content").unwrap();
    let (status, _, error) = run(&fixture("vivo/android-v1-sdr-01.jpg"), &output, "jpeg");
    assert_eq!(status, 1);
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(fs::read(&output).unwrap(), b"existing user content");
}

#[test]
fn google_output_never_creates_a_pvt_package_ancestor() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("not-created.pvt");
    let output = package.join("captureMP.jpg");
    let (status, _, error) = run(&fixture("vivo/android-v1-sdr-01.jpg"), &output, "jpeg");
    assert_eq!(status, 1);
    assert!(error.contains("PVT"), "{error}");
    assert!(!package.exists());
}

#[test]
fn google_default_name_is_recognizable_and_skips_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("capture.jpg");
    fs::copy(fixture("vivo/android-v1-sdr-01.jpg"), &input).unwrap();
    let input_before = fs::read(&input).unwrap();
    let previous = dir.path().join("captureMP.jpg");
    fs::write(&previous, b"previous output").unwrap();
    let args = [
        OsString::from("convert"),
        input.as_os_str().to_os_string(),
        OsString::from("--motion-format"),
        OsString::from("jpeg"),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert_eq!(
        xdremux_cli::run_from(args, &mut stdout, &mut stderr),
        0,
        "{}",
        String::from_utf8_lossy(&stderr)
    );
    assert_eq!(fs::read(&previous).unwrap(), b"previous output");
    assert_eq!(fs::read(&input).unwrap(), input_before);
    let output = dir.path().join("capture (2)MP.jpg");
    assert!(output.is_file());
    assert!(String::from_utf8(stdout)
        .unwrap()
        .contains(&output.display().to_string()));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn google_output_rejects_transcoding_and_nonconforming_name() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture("vivo/android-v1-sdr-01.jpg");
    let output = dir.path().join("captureMP.heic");
    let (status, _, error) = run(&input, &output, "heic");
    assert_eq!(status, 1);
    assert!(error.contains("transcoding"), "{error}");
    assert!(!output.exists());

    let bad_name = dir.path().join("capture.jpg");
    let (status, _, error) = run(&input, &bad_name, "jpeg");
    assert_eq!(status, 1);
    assert!(error.contains("MP.jpg"), "{error}");
    assert!(!bad_name.exists());
}

#[test]
fn ultra_hdr_gain_map_resource_is_byte_identical_after_google_jpeg_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let input = fixture("xiaomi/android-v1-ultrahdr-01.jpg");
    let output = dir.path().join("retainedMP.jpg");
    let (status, stdout, error) = run_with_args(vec![
        "convert".into(),
        input.as_os_str().into(),
        "-o".into(),
        output.as_os_str().into(),
        "--motion-format".into(),
        "jpeg".into(),
        "--json".into(),
    ]);
    assert_eq!(status, 0, "{error}");
    let receipt: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(receipt["command"], "convert");
    assert_eq!(receipt["succeeded"], 1);
    let source = fs::read(input).unwrap();
    let encoded = fs::read(output).unwrap();
    let before =
        MotionPhoto::parse(Input::SingleFile(&source), ParseOptions::compatible()).unwrap();
    let after = MotionPhoto::parse(Input::SingleFile(&encoded), ParseOptions::strict()).unwrap();
    let gain_maps = |asset: &MotionPhoto<'_>| {
        asset
            .resources()
            .filter(|r| {
                r.vendor_role
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("GainMap"))
            })
            .map(|r| {
                let mut bytes = Vec::new();
                asset.extract(r, &mut bytes).unwrap();
                bytes
            })
            .collect::<Vec<_>>()
    };
    assert!(
        !gain_maps(&before).is_empty(),
        "fixture must contain an XMP GainMap entry"
    );
    assert_eq!(gain_maps(&before), gain_maps(&after));
}

#[test]
fn non_mp42_video_brand_is_preserved_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = fs::read(fixture("vivo/android-v1-sdr-01.jpg")).unwrap();
    let ftyp = source
        .windows(4)
        .rposition(|bytes| bytes == b"ftyp")
        .unwrap();
    assert_eq!(&source[ftyp + 4..ftyp + 8], b"mp42");
    source[ftyp + 4..ftyp + 8].copy_from_slice(b"isom");
    let input = dir.path().join("sourceMP.jpg");
    fs::write(&input, &source).unwrap();
    let output = dir.path().join("preservedMP.jpg");
    let (status, _, error) = run_with_args(vec![
        "convert".into(),
        input.as_os_str().into(),
        "-o".into(),
        output.as_os_str().into(),
        "--motion-format".into(),
        "jpeg".into(),
    ]);
    assert_eq!(status, 0, "{error}");
    let encoded = fs::read(output).unwrap();
    let before =
        MotionPhoto::parse(Input::SingleFile(&source), ParseOptions::compatible()).unwrap();
    let after = MotionPhoto::parse(Input::SingleFile(&encoded), ParseOptions::strict()).unwrap();
    let video_before = before.motion_video_bytes().unwrap();
    let video_after = after.motion_video_bytes().unwrap();
    assert_eq!(&video_before[8..12], b"isom");
    assert_eq!(video_before, video_after);
    assert_eq!(
        xdremux_motion_photo::apple::media_payloads(before.motion_video_bytes().unwrap()).unwrap(),
        xdremux_motion_photo::apple::media_payloads(after.motion_video_bytes().unwrap()).unwrap()
    );
}
