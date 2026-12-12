use std::process::Command;

#[test]
fn dng_styles_explains_its_inputs_and_never_replaces_a_file() {
    let cli = env!("CARGO_BIN_EXE_xdremux");
    let help = Command::new(cli)
        .args(["--lang", "en", "dng-styles", "--help"])
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let usage = String::from_utf8(help.stdout).unwrap();
    assert!(
        usage.contains("B-conservative") && usage.contains("--input") && usage.contains("--output")
    );
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("example.dng");
    let output = dir.path().join("out.heic");
    std::fs::write(&source, b"II*\0\x08\0\0\0").unwrap();
    std::fs::write(&output, b"existing").unwrap();
    for (destination, reason) in [
        (&source, "new .heic"),
        (&output, "destination already exists"),
        (&dir.path().join("new.heic"), "invalid DNG TIFF"),
    ] {
        // Preflight must reject every case before starting an adapter.
        let result = Command::new(cli)
            .env("XDREMUX_APPLE_ADAPTER", cli)
            .args(["--lang", "en", "dng-styles", "--input"])
            .arg(&source)
            .arg("--output")
            .arg(destination)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        let error = String::from_utf8_lossy(&result.stderr);
        let expected = if cfg!(target_os = "macos") {
            reason
        } else {
            "requires the macOS Apple adapter"
        };
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(std::fs::read(source).unwrap(), b"II*\0\x08\0\0\0");
    assert_eq!(std::fs::read(output).unwrap(), b"existing");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}
