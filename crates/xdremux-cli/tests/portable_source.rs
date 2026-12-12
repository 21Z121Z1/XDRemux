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
