use xdremux_cli::run_from;

#[test]
fn cli_help_renders_non_empty_descriptions_in_english_and_chinese_after_attribute_conversion() {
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
            let out = String::from_utf8(stdout).unwrap();
            assert!(
                out.len() > 80,
                "help text for {base_args:?} ({lang}) must preserve clap option descriptions"
            );
        }
    }
}
