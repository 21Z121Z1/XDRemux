#[test]
fn cinematic_is_selected_through_unified_convert_apple_flag() {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = xdremux_cli::run_from(["convert", "--help"], &mut stdout, &mut stderr);
    assert_eq!(status, 0);
    let help = String::from_utf8(stdout).unwrap();
    for option in [
        "<INPUT>...",
        "--output",
        "--apple",
        "--focal-length-35mm",
        "--aperture",
    ] {
        assert!(help.contains(option), "missing {option}: {help}");
    }
    assert!(stderr.is_empty());
}

#[test]
fn cinematic_configuration_requires_the_feature_and_rejects_image_intents() {
    for other in ["styles", "portrait", "portrait-oppo"] {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            xdremux_cli::run_from(
                [
                    "convert",
                    "clip.mov",
                    "--apple",
                    &format!("cinematic,{other}")
                ],
                &mut stdout,
                &mut stderr
            ),
            2
        );
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("not yet supported"));
    }
    for parameter in ["--focal-length-35mm", "--aperture"] {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            xdremux_cli::run_from(
                ["convert", "clip.mov", parameter, "3"],
                &mut stdout,
                &mut stderr
            ),
            2
        );
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("--apple cinematic"));
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn cinematic_command_rejects_unsupported_platform_before_opening_input() {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = xdremux_cli::run_from(
        [
            "convert",
            "missing.mp4",
            "-o",
            "pending.mov",
            "--apple",
            "cinematic",
        ],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(status, 1);
    assert!(stdout.is_empty());
    assert!(String::from_utf8(stderr)
        .unwrap()
        .contains("requires macOS"));
}
