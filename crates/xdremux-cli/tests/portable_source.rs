use std::{fs, path::Path, process::Command};

fn portable(input: &Path, output: &Path, profile: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_xdremux"));
    let absent = output.with_extension("absent");
    command
        .env("XDREMUX_APPLE_ADAPTER", &absent)
        .env("XDREMUX_INFER", &absent)
        .args(["--lang", "en", "convert"])
        .arg(input)
        .args([
            "--apple",
            profile,
            "--inference-backend",
            "portable",
            "--models-dir",
        ])
        .arg(absent)
        .arg("-o")
        .arg(output);
    command
}

#[test]
fn oppo_keeps_only_the_captured_mattes_without_models() {
    let dir = tempfile::tempdir().unwrap();
    for n in [1, 2] {
        let input = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-0{n}.heic"
        ));
        let output = dir.path().join(format!("portrait-{n}.heic"));
        let mut command = portable(&input, &output, "portrait-oppo");
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = fs::read(&output).unwrap();
        assert!(xdremux_heif::validate_portable_portrait_heif(&bytes).is_err());
        let facts =
            xdremux_heif::validate_portable_oppo_portrait_heif(&bytes, n == 2, n == 2).unwrap();
        assert!(facts.has_focus_xmp && facts.has_hdr_gain_map);
        assert!(
            xdremux_heif::validate_portable_oppo_portrait_heif(&bytes, n != 2, n == 2).is_err()
        );
        assert!(
            xdremux_heif::validate_portable_oppo_portrait_heif(&bytes, n == 2, n != 2).is_err()
        );
        let next = command.output().unwrap();
        assert!(!next.status.success());
        assert_eq!(bytes, fs::read(output).unwrap());
    }
}

#[test]
fn portable_cinematic_requires_a_lens_without_probing_the_apple_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("video.mov");
    let output = dir.path().join("pending.mov");
    fs::write(&input, b"no video").unwrap();
    let mut command = portable(&input, &output, "cinematic");
    let failure = command.output().unwrap();
    assert!(!failure.status.success());
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(error.contains("--focal-length-35mm"), "{error}");
    assert!(!command
        .args(["--focal-length-35mm", "35"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!output.exists());
    assert_eq!(fs::read(input).unwrap(), b"no video");
}

#[path = "../../test_support/avc_movie.rs"]
mod avc_movie;

#[test]
fn pending_cinematic_preserves_media_and_never_replaces_a_destination() {
    use xdremux_format::isobmff::parse_boxes;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("ordinary.mov");
    let output = dir.path().join("pending.mov");
    let original = avc_movie::movie(20, 28);
    fs::write(&input, &original).unwrap();
    let mut command = portable(&input, &output, "cinematic");
    command.args(["--focal-length-35mm", "35", "--json"]);
    let first = command.output().unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(receipt["successes"][0]["kind"], "cinematic");
    let pending = fs::read(&output).unwrap();
    let top = parse_boxes(&pending, 0..pending.len()).unwrap();
    let media = top
        .iter()
        .filter(|b| b.kind.as_bytes() == b"mdat")
        .map(|b| &pending[b.payload_range()])
        .collect::<Vec<_>>();
    assert_eq!(media.len(), 2);
    assert_eq!(media[0], b"aabbcc");
    assert_eq!(media[1].len(), 3 * 292);
    fs::write(&output, b"existing user output").unwrap();
    let again = command.output().unwrap();
    assert!(!again.status.success());
    let failure: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(failure["failed"], 1);
    assert_eq!(fs::read(output).unwrap(), b"existing user output");
    assert_eq!(fs::read(input).unwrap(), original);
}

#[test]
fn inconsistent_decode_duration_cannot_publish_a_pending_movie() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("short.mov");
    let output = dir.path().join("pending.mov");
    let mut bytes = avc_movie::movie(20, 28);
    // Shift the decode step while keeping every PTS within the declared edit.
    let stts = bytes.windows(4).position(|s| s == b"stts").unwrap();
    bytes[stts + 16..stts + 20].copy_from_slice(&19u32.to_be_bytes());
    fs::write(&input, &bytes).unwrap();
    let result = portable(&input, &output, "cinematic")
        .args(["--focal-length-35mm", "35"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!output.exists());
    assert_eq!(fs::read(input).unwrap(), bytes);
}
