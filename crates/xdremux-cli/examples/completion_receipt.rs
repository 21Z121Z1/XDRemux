//! Independently verify the existing HEAD-bound completion receipt.
use serde_json::Value;
use std::io;
use std::process::{Command, ExitCode};

type Result<T> = std::result::Result<T, String>;
const REQUIRED: [&str; 4] = [
    "initial_tracked_tree_clean",
    "diff_check_passed",
    "head_unchanged",
    "final_tracked_tree_clean",
];

fn git(args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

fn oid(raw: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(raw).map_err(|error| error.to_string())?;
    let value = text.trim();
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("expected Git object identity".into());
    }
    Ok(value.to_owned())
}

fn hex(raw: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    raw.iter()
        .flat_map(|byte| {
            [
                char::from(DIGITS[usize::from(byte >> 4)]),
                char::from(DIGITS[usize::from(byte & 15)]),
            ]
        })
        .collect()
}

fn records(raw: &[u8]) -> Vec<String> {
    raw.split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(hex)
        .collect()
}

fn flags(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == REQUIRED.len()
            && REQUIRED
                .iter()
                .all(|key| map.get(*key) == Some(&Value::Bool(true)))
    })
}

fn verify(receipt: &Value) -> Result<bool> {
    let head = oid(git(&["rev-parse", "--verify", "HEAD^{commit}"])?)?;
    let base = receipt["base_commit"]
        .as_str()
        .ok_or("receipt base_commit is missing")?;
    let base = oid(base.as_bytes().to_vec())?;
    let merge = oid(git(&["merge-base", &base, &head])?)?;
    let changed = records(&git(&[
        "diff",
        "--no-renames",
        "--name-only",
        "-z",
        "--diff-filter=ACDMRTUXB",
        &merge,
        &head,
        "--",
    ])?);
    let status = git(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=no",
    ])?;
    let checks = receipt["checks"].as_array();
    Ok(receipt["schema_version"].as_u64() == Some(1)
        && receipt["passed"] == true
        && receipt["head_commit"] == head.as_str()
        && receipt["changed_files_hex"] == serde_json::json!(changed)
        && status.is_empty()
        && checks.is_some_and(|items| {
            !items.is_empty() && items.iter().all(|check| check["passed"] == true)
        })
        && flags(&receipt["builtins"]))
}

fn main() -> ExitCode {
    let result = serde_json::from_reader(io::stdin().lock())
        .map_err(|error| error.to_string())
        .and_then(|receipt| verify(&receipt));
    match result {
        Ok(true) => {
            println!("PASS Rust verified completion receipt");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("FAIL Rust receipt is stale, incomplete, failed, or does not match HEAD");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("Rust receipt verification error: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_nul_delimited_path_bytes() {
        assert_eq!(
            records(b"a\nb\0bad-\xff.rs\0"),
            ["610a62", "6261642dff2e7273"]
        );
    }

    #[test]
    fn builtins_require_exact_set_of_true_flags() {
        let mut value = serde_json::json!({
            "initial_tracked_tree_clean": true,
            "diff_check_passed": true,
            "head_unchanged": true,
            "final_tracked_tree_clean": true,
        });
        assert!(flags(&value));
        value["head_unchanged"] = Value::Bool(false);
        assert!(!flags(&value));
        value["head_unchanged"] = Value::Bool(true);
        value["unexpected"] = Value::Bool(true);
        assert!(!flags(&value));
    }
}
