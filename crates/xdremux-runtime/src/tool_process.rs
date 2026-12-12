//! Bounded native command execution for camera and RAW helpers.
use crate::{Result, RuntimeError};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) const MAX_JSON: usize = 1_048_576;
const MAX_DIAGNOSTICS: usize = 65_536;

struct ToolProcess(Child);

impl Drop for ToolProcess {
    fn drop(&mut self) {
        // Also stop FFmpeg or any other descendants holding the pipes open.
        if let Some(pid) = rustix::process::Pid::from_raw(self.0.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_pipe(
    pipe: impl Read + Send + 'static,
    limit: usize,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    receiver
}

pub(crate) fn run_tool(
    command: &mut Command,
    context: &'static str,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut child = ToolProcess(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| RuntimeError::external(context, error))?,
    );
    let stdout = read_pipe(child.0.stdout.take().expect("piped stdout"), MAX_JSON);
    let stderr = read_pipe(
        child.0.stderr.take().expect("piped stderr"),
        MAX_DIAGNOSTICS,
    );
    let started = Instant::now();
    let mut output = None;
    let mut diagnostics = None;
    let mut status = None;
    loop {
        for (receiver, destination, limit) in [
            (&stdout, &mut output, MAX_JSON),
            (&stderr, &mut diagnostics, MAX_DIAGNOSTICS),
        ] {
            if destination.is_none() {
                if let Ok(result) = receiver.try_recv() {
                    let bytes = result.map_err(|error| RuntimeError::external(context, error))?;
                    if bytes.len() > limit {
                        return Err(RuntimeError::new(
                            context,
                            "helper output exceeded its byte limit",
                        ));
                    }
                    *destination = Some(bytes);
                }
            }
        }
        if status.is_none() {
            status = child
                .0
                .try_wait()
                .map_err(|error| RuntimeError::external(context, error))?;
        }
        if let (Some(status), Some(output), Some(diagnostics)) = (&status, &output, &diagnostics) {
            if !status.success() {
                return Err(RuntimeError::new(
                    context,
                    format!("helper {status}: {}", String::from_utf8_lossy(diagnostics)),
                ));
            }
            return Ok(output.clone());
        }
        if started.elapsed() >= timeout {
            return Err(RuntimeError::new(context, "helper timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
