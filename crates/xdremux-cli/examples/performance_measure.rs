//! Measure one macOS benchmark command using the same /usr/bin/time -l
//! accounting contract as the original collector. Do not include this helper's
//! own startup in the recorded wall time.
use serde_json::json;
use std::io;
use std::process::{Command, ExitCode};
use std::time::Instant;

fn peak_rss(stderr: &str) -> Option<u64> {
    stderr.lines().find_map(|line| {
        let (number, label) = line.trim().split_once(char::is_whitespace)?;
        if label.trim() == "maximum resident set size" {
            number.parse().ok()
        } else {
            None
        }
    })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return Err("usage: performance_measure COMMAND [ARGS ...]".into());
    }
    let start = Instant::now();
    let output = Command::new("/usr/bin/time")
        .arg("-l")
        .args(&args)
        .output()?;
    let elapsed = start.elapsed().as_secs_f64();
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    if !output.status.success() {
        return Err(format!(
            "command failed with exit code {:?}: {args:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        )
        .into());
    }
    let rss = peak_rss(&stderr).ok_or_else(|| {
        format!("could not parse maximum resident set size from /usr/bin/time output:\n{stderr}")
    })?;
    serde_json::to_writer(
        io::stdout().lock(),
        &json!({
            "wall_seconds": elapsed,
            "peak_rss_bytes": rss,
            "stdout": stdout,
            "stderr": stderr,
        }),
    )?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_darwin_bytes_not_other_memory_metrics() {
        assert_eq!(
            peak_rss("  1234 maximum resident set size\n  444 peak memory footprint\n"),
            Some(1234)
        );
        assert_eq!(peak_rss("  444 peak memory footprint\n"), None);
        assert_eq!(peak_rss("  -1 maximum resident set size\n"), None);
        assert_eq!(peak_rss("  12 maximum resident set size extra\n"), None);
    }
}
