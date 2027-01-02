#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    xdremux_ci::select_checks::cli_main(std::env::args().skip(1))
}
