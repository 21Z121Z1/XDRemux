#![forbid(unsafe_code)]

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    ExitCode::from(xdremux_cli::run_dev_from(
        std::env::args_os().skip(1),
        &mut stdout,
        &mut stderr,
    ))
}
