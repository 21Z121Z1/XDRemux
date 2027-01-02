#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const OUTPUT_TAIL_LIMIT: usize = 16_000;

#[derive(Debug, Clone)]
pub struct RunResult {
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_seconds: f64,
    pub stdout: String,
    pub stderr: String,
}

impl RunResult {
    pub fn passed(&self) -> bool {
        self.exit_code == 0 && !self.timed_out
    }
}

pub fn output_tail(value: &str) -> String {
    if value.len() <= OUTPUT_TAIL_LIMIT {
        return value.to_owned();
    }
    let mut start = value.len() - OUTPUT_TAIL_LIMIT;
    while start < value.len() && !value.is_char_boundary(start) {
        start += 1;
    }
    value[start..].to_owned()
}

pub fn run_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    stdin_bytes: Option<&[u8]>,
    timeout: Option<Duration>,
) -> RunResult {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for (k, v) in env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return RunResult {
                exit_code: 127,
                timed_out: false,
                duration_seconds: started.elapsed().as_secs_f64(),
                stdout: String::new(),
                stderr: err.to_string(),
            };
        }
    };

    if let Some(input) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let owned = input.to_vec();
            thread::spawn(move || {
                let _ = stdin.write_all(&owned);
            });
        }
    }

    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut timed_out = false;
    let status = if let Some(limit) = timeout {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if started.elapsed() >= limit {
                        timed_out = true;
                        terminate_child_tree(&mut child);
                        break child.wait().ok();
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break None,
            }
        }
    } else {
        child.wait().ok()
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    let exit_code = if timed_out {
        124
    } else {
        status.and_then(|s| s.code()).unwrap_or(1)
    };
    RunResult {
        exit_code,
        timed_out,
        duration_seconds: started.elapsed().as_secs_f64(),
        stdout,
        stderr,
    }
}

fn terminate_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id().to_string();
        let _ = Command::new("pkill")
            .args(["-TERM", "-P", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

pub fn run_checked(
    program: &str,
    args: &[&str],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    timeout: Option<Duration>,
) -> Result<RunResult, String> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let res = run_command(program, &owned, cwd, env, None, timeout);
    if !res.passed() {
        return Err(format!(
            "command `{program} {}` failed (exit={}, timed_out={}):\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            res.exit_code,
            res.timed_out,
            output_tail(&res.stdout),
            output_tail(&res.stderr),
        ));
    }
    Ok(res)
}

pub fn default_jobs() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 8)
}

pub fn parse_jobs(raw: &str) -> Result<usize, String> {
    if raw.eq_ignore_ascii_case("auto") {
        return Ok(default_jobs());
    }
    let parsed: usize = raw.parse().map_err(|_| {
        format!("invalid --jobs value '{raw}' (expected positive integer or 'auto')")
    })?;
    if parsed == 0 {
        return Err("--jobs must be at least 1".into());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_tail_respects_utf8_boundaries() {
        let s = "中".repeat(6000); // 18000 bytes
        let tail = output_tail(&s);
        assert!(tail.len() <= OUTPUT_TAIL_LIMIT);
        assert!(tail.chars().all(|c| c == '中'));
    }
}
