//! Conservative observation of an owned simctl boot monitor. A completed
//! monitor is not a Photos readiness or native import guarantee.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::process::ExitCode;

const UNKNOWN: &str = "boot monitor did not report a recognized successful terminal state";
const FOREIGN: &str = "boot monitor output does not identify the owned simulator";

fn header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("Monitoring boot status for ")?;
    let (name, suffix) = rest.rsplit_once(" (")?;
    let id = suffix.strip_suffix(").")?;
    if !name.is_empty() && id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        Some(id)
    } else {
        None
    }
}

struct Event<'a> {
    status: &'a str,
    terminal: bool,
    elapsed: &'a str,
    message: &'a str,
}

fn event<'a>(line: &'a str, message: &'a str) -> Option<Event<'a>> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (stamp, body) = line.strip_prefix('[')?.split_once("] Status=")?;
    if stamp.is_empty() || stamp.contains(['\r', ']']) {
        return None;
    }
    let (status, body) = body.split_once(", isTerminal=")?;
    let (terminal, elapsed) = body.split_once(", Elapsed=")?;
    let elapsed = elapsed.strip_suffix('.')?;
    let message = message.split('\r').next()?;
    if status.is_empty()
        || !status.bytes().all(|b| b.is_ascii_digit())
        || elapsed.is_empty()
        || !elapsed.bytes().all(|b| b.is_ascii_digit() || b == b':')
        || message.is_empty()
    {
        return None;
    }
    let terminal = match terminal {
        "YES" => true,
        "NO" => false,
        _ => return None,
    };
    Some(Event {
        status,
        terminal,
        elapsed,
        message: message.trim(),
    })
}

fn observe(raw: &[u8], owned: &str) -> Value {
    let digest = Sha256::digest(raw);
    let sha = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");
    let mut facts = json!({
        "state": "blocked",
        "owned_udid": owned,
        "stdout_sha256": sha,
        "reason": UNKNOWN,
    });
    let Ok(text) = std::str::from_utf8(raw) else {
        return facts;
    };
    // Split on LF, not lines(): the original header requires an exact suffix.
    let lines: Vec<_> = text.split('\n').collect();
    let headers: Vec<_> = lines.iter().filter_map(|line| header(line)).collect();
    if headers.len() != 1 || headers[0].to_ascii_uppercase() != owned {
        facts["reason"] = json!(FOREIGN);
        return facts;
    }
    let mut terminals = 0;
    let mut final_event = None;
    let mut index = 0;
    while index + 1 < lines.len() {
        if let Some(observed) = event(lines[index], lines[index + 1]) {
            terminals += usize::from(observed.terminal);
            final_event = Some((index + 1, observed));
            index += 2;
        } else {
            index += 1;
        }
    }
    let Some((last_line, last)) = final_event else {
        return facts;
    };
    let Ok(status) = last.status.parse::<u64>() else {
        return facts;
    };
    facts["status"] = json!(status);
    facts["terminal"] = json!(last.terminal);
    facts["elapsed"] = json!(last.elapsed);
    facts["message"] = json!(last.message);
    let message_remainder = lines[last_line]
        .split_once('\r')
        .map_or("", |(_, tail)| tail);
    if terminals == 1
        && last.terminal
        && last.status == "4294967295"
        && last.message == "Finished"
        && message_remainder.trim().is_empty()
        && lines[last_line + 1..]
            .iter()
            .all(|line| line.trim().is_empty())
    {
        facts["state"] = json!("completed");
        if let Some(fields) = facts.as_object_mut() {
            fields.remove("reason");
        }
    } else if last.status == "3" && last.terminal {
        facts["reason"] = json!("boot monitor reported Data Migration Failed (terminal status 3)");
    }
    facts
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let owned = std::env::args()
        .nth(1)
        .ok_or("owned simulator UDID is required")?;
    let mut raw = Vec::new();
    io::stdin().read_to_end(&mut raw)?;
    serde_json::to_writer(io::stdout().lock(), &observe(&raw, &owned))?;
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
    fn actual_terminal_migration_failure_remains_blocked() {
        let bytes =
            include_bytes!("../../../tests/fixtures/pvt_boot_status/data-migration-failed.stdout");
        let receipt = observe(bytes, "481E73B6-B8CB-49EC-9C8F-42C86B91A2E2");
        assert_eq!(receipt["state"], "blocked");
        assert_eq!(receipt["status"], 3);
        assert_eq!(receipt["terminal"], true);
        assert_eq!(receipt["message"], "Data Migration Failed");
    }
}
