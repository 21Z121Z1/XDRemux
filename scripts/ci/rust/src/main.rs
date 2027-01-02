#![forbid(unsafe_code)]

use std::env;
use std::process::ExitCode;

fn print_help() {
    println!(
        "xdremux-ci — unified zero-dependency Rust CI framework for XDRemux\n\
         \n\
         Subcommands:\n\
           select-checks        Select CI jobs, plans, and apple_native routing from Git diff\n\
           cache-environment    Print host ABI + native HEVC provider cache fingerprint\n\
           gate                 Run, verify, or merge-verify HEAD-bound completion receipts\n\
           test-runner          Parallel & balanced-sharded Cargo test scheduler\n\
           native-cache         Seal or fail-closed verify prebuilt native HEVC dependency caches\n\
           release-gate         Fail-closed exact-SHA release eligibility gate\n\
           cli-smoke            Canonical Rust CLI smoke, help surface, and --target oppo check\n\
           conformance          Build once and run all Rust component conformance suites in parallel\n\
           motion-fixtures      Verify SHA-256 and convert all 14 Motion Photo fixtures in parallel\n\
           apple-handshake      Real Apple adapter handshake, persistent JSON-lines, and Vision scheduling\n\
           apple-portrait       Minimal real Apple Vision 5-matte Portrait consumer check\n\
           apple-oppo-portrait  Minimal real ImageIO/CoreImage OPPO Portrait check with Vision guard\n\
           apple-styles         Minimal real Apple Styles + 89-frame Live Photo Mode A consumer check\n\
           apple-texture        Minimal concurrent real XDTextureNative SPI consumer check\n\
           apple-orientation    Real Apple ImageIO coded orientation readback check\n\
           local-accept         Full local macOS Apple Silicon end-to-end acceptance run"
    );
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        print_help();
        return ExitCode::from(2);
    };
    match cmd.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            ExitCode::SUCCESS
        }
        "select-checks" => xdremux_ci::select_checks::cli_main(args),
        "cache-environment" => xdremux_ci::cache_environment::cli_main(args),
        "gate" => xdremux_ci::gate::cli_main(args),
        "test-runner" => xdremux_ci::test_runner::cli_main(args),
        "native-cache" => xdremux_ci::native_cache::cli_main(args),
        "release-gate" => xdremux_ci::release_gate::cli_main(args),
        "cli-smoke" | "conformance" | "motion-fixtures" => {
            xdremux_ci::portable_checks::cli_main(&cmd, args)
        }
        "apple-handshake"
        | "apple-portrait"
        | "apple-oppo-portrait"
        | "apple-styles"
        | "apple-texture"
        | "apple-orientation"
        | "local-accept"
        | "internal-vision-guard-proxy"
        | "internal-texture-observer-proxy" => xdremux_ci::apple_checks::cli_main(&cmd, args),
        other => {
            eprintln!("xdremux-ci: unknown subcommand '{other}' (run `xdremux-ci --help`)");
            ExitCode::from(2)
        }
    }
}
