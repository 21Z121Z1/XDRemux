use xdremux_cli::run_from;

#[test]
fn cli_help_preserves_commands_options_and_localized_descriptions() {
    let subcommands: &[&[&str]] = &[
        &["--help"],
        &["inspect", "--help"],
        &["convert", "--help"],
        &["batch", "--help"],
        &["categorize", "--help"],
        &["validate", "--help"],
        &["hdr-look", "--help"],
        &["reconstruct-styles", "--help"],
    ];

    for lang in ["en", "zh-CN"] {
        for &base_args in subcommands {
            let mut args: Vec<String> = vec!["--lang".to_owned(), lang.to_owned()];
            args.extend(base_args.iter().map(|s| (*s).to_owned()));
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_from(args, &mut stdout, &mut stderr);
            assert_eq!(
                code,
                0,
                "help for {base_args:?} ({lang}) must exit 0; stderr={}",
                String::from_utf8_lossy(&stderr)
            );
            assert!(stderr.is_empty(), "{base_args:?} ({lang}): {stderr:?}");
            let out = String::from_utf8(stdout).unwrap();
            // Clap strips terminal periods from doc comments and may wrap help.
            let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(out.contains("--help"));
            assert!(out.contains("--lang"));
            let description = match (base_args[0], lang) {
                ("--help", "en") => "Convert and inspect ProXDR and Motion Photo assets",
                ("--help", _) => "转换和检查 ProXDR 与 Motion Photo 资源",
                ("inspect", "en") => "Inspect one input without converting it",
                ("inspect", _) => "检查一个输入文件，不进行转换。",
                ("convert", "en") => "Convert one supported source",
                ("convert", _) => "转换一个支持的输入文件。",
                ("batch", "en") => "Convert a deterministic batch",
                ("batch", _) => "批量转换支持的资源。",
                ("categorize", "en") => "Classify photo assets",
                ("categorize", _) => "分类照片资源",
                ("validate", "en") => "Validate one canonical output",
                ("validate", _) => "验证一个标准输出",
                ("hdr-look", "en") => "Remove local tone mapping from still photos",
                ("hdr-look", _) => "移除静态照片的局部色调映射",
                ("reconstruct-styles", "en") => "Reconstruct relative scene HDR",
                ("reconstruct-styles", _) => "重建相对场景 HDR",
                _ => unreachable!(),
            };
            assert!(
                normalized.contains(description),
                "missing description: {description}; {base_args:?} ({lang}):\n{out}"
            );
            if base_args[0] == "hdr-look" {
                for option in [
                    "--de-ltm",
                    "--no-de-ltm",
                    "--hdr-upconvert",
                    "--no-hdr-upconvert",
                    "--output-dir",
                    "--recursive",
                    "--max-edge",
                    "--dry-run",
                    "--json",
                ] {
                    assert!(
                        out.split_whitespace().any(|word| word == option),
                        "missing option: {option}"
                    );
                }
                assert!(!out.contains("--headroom"));
            }
            if base_args[0] == "convert" {
                for option in [
                    "--input",
                    "--output",
                    "--hdr-profile",
                    "--live-photo-output",
                    "--oppo-compatible",
                    "--apple-portrait",
                    "--apple-styles",
                ] {
                    assert!(out.contains(option), "missing option: {option}");
                }
            }
        }
    }
}
