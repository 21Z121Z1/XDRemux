use xdremux_cli::{run_dev_from, run_from};

#[test]
fn cli_help_preserves_commands_options_and_localized_descriptions() {
    let public_subcommands: &[&[&str]] = &[
        &["--help"],
        &["convert", "--help"],
        &["categorize", "--help"],
        &["hdr-look", "--help"],
        &["models", "--help"],
    ];
    let dev_subcommands: &[&[&str]] = &[
        &["--help"],
        &["inspect", "--help"],
        &["validate", "--help"],
        &["reconstruct-styles", "--help"],
    ];

    for lang in ["en", "zh-CN"] {
        for &base_args in public_subcommands {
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
            let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(out.contains("--help"));
            assert!(out.contains("--lang"));
            let description = match (base_args[0], lang) {
                ("--help", "en") => "Convert, organize, and render HDR look",
                ("--help", _) => "转换、整理并重塑 ProXDR",
                ("convert", "en") => "Convert one or more supported files or directories",
                ("convert", _) => "转换一个或多个支持的输入文件或目录。",
                ("categorize", "en") => "Classify photo assets",
                ("categorize", _) => "分类照片资源",
                ("hdr-look", "en") => "Render HDR stills and Live Photos",
                ("hdr-look", _) => "为静态照片和实况照片生成",
                ("models", "en") => "List or verify local portable ONNX models",
                ("models", _) => "查看或校验本地跨平台便携式 ONNX 模型清单与运行环境。",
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
                    "--output",
                    "--recursive",
                    "--motion-format",
                    "--dry-run",
                    "--json",
                ] {
                    assert!(
                        out.split_whitespace().any(|word| word == option),
                        "missing option: {option}\n{out}"
                    );
                }
                assert!(!out.contains("--headroom"));
                assert!(!out.contains("--max-edge"));
                assert!(!out.contains("--output-dir"));
                assert!(!out.contains("--live-photo-output"));
            }
            if base_args[0] == "convert" {
                for option in [
                    "--output",
                    "--in-place",
                    "--recursive",
                    "--target",
                    "--motion-format",
                    "--apple",
                    "--inference-backend",
                    "--models-dir",
                    "--model-profile",
                    "--allow-research-models",
                    "--jobs",
                    "--resume",
                    "--categorize",
                    "--yes",
                    "--json",
                ] {
                    assert!(out.contains(option), "missing option: {option}\n{out}");
                }
            }
        }

        for &base_args in dev_subcommands {
            let mut args: Vec<String> = vec!["--lang".to_owned(), lang.to_owned()];
            args.extend(base_args.iter().map(|s| (*s).to_owned()));
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_dev_from(args, &mut stdout, &mut stderr);
            assert_eq!(
                code,
                0,
                "dev help for {base_args:?} ({lang}) must exit 0; stderr={}",
                String::from_utf8_lossy(&stderr)
            );
            assert!(stderr.is_empty(), "{base_args:?} ({lang}): {stderr:?}");
            let out = String::from_utf8(stdout).unwrap();
            let normalized = out.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(out.contains("--help"));
            assert!(out.contains("--lang"));
            let description = match (base_args[0], lang) {
                ("--help", "en") => "Internal development, validation, and research diagnostics",
                ("--help", _) => "XDRemux 内部开发、验证与研究诊断工具。",
                ("inspect", "en") => "Inspect one input without converting it",
                ("inspect", _) => "检查一个输入文件，不进行转换。",
                ("validate", "en") => "Validate one canonical output",
                ("validate", _) => "验证一个标准输出",
                ("reconstruct-styles", "en") => "Reconstruct relative scene HDR",
                ("reconstruct-styles", _) => "重建相对场景 HDR",
                _ => unreachable!(),
            };
            assert!(
                normalized.contains(description),
                "missing dev description: {description}; {base_args:?} ({lang}):\n{out}"
            );
        }
    }
}
