#![forbid(unsafe_code)]

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn git_raw(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

pub fn repository_root() -> Result<PathBuf, String> {
    let cwd = env::current_dir().map_err(|e| e.to_string())?;
    let root = git_raw(&cwd, &["rev-parse", "--show-toplevel"])?;
    let root = root
        .strip_suffix(b"\r\n")
        .or_else(|| root.strip_suffix(b"\n"))
        .unwrap_or(&root);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(root)))
    }
    #[cfg(not(unix))]
    {
        let text = std::str::from_utf8(root).map_err(|e| e.to_string())?;
        Ok(PathBuf::from(text))
    }
}

pub fn resolve_commit(repo: &Path, rev: &str) -> Result<String, String> {
    let out = git_raw(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

pub fn merge_base(repo: &Path, base: &str, head: &str) -> Result<String, String> {
    let out = git_raw(repo, &["merge-base", base, head])?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

pub fn nul_records(raw: &[u8]) -> Vec<Vec<u8>> {
    raw.split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.to_vec())
        .collect()
}

pub fn changed_files_raw(repo: &Path, base: &str, head: &str) -> Result<Vec<Vec<u8>>, String> {
    let merge = merge_base(repo, base, head)?;
    let raw = git_raw(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "--diff-filter=ACDMRTUXB",
            &merge,
            head,
            "--",
        ],
    )?;
    Ok(nul_records(&raw))
}

pub fn tracked_status_raw(repo: &Path) -> Result<Vec<Vec<u8>>, String> {
    let raw = git_raw(
        repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=no",
        ],
    )?;
    Ok(nul_records(&raw))
}

pub fn diff_check(repo: &Path, base: &str, head: &str) -> Result<(bool, String), String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["diff", "--check", &format!("{base}...{head}")])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git diff --check: {e}"))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((output.status.success(), combined))
}
