#![forbid(unsafe_code)]

use std::env;
use std::path::PathBuf;
use std::process::{Command, Output};

fn version(output: Output) -> Result<String, Box<dyn std::error::Error>> {
    if !output.status.success() {
        return Err(format!(
            "native provider query failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let stdout = String::from_utf8(output.stdout)?;
    let version = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    if version.is_empty() {
        return Err("native provider version is empty".into());
    }
    Ok(version)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = env::args().nth(1).ok_or("a native provider is required")?;
    let native = match provider.as_str() {
        "pinned" => {
            let digest = env::var("XDREMUX_NATIVE_MANIFEST")?;
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("the pinned native provider requires a manifest fingerprint".into());
            }
            digest
        }
        "system" if cfg!(windows) => {
            let root = PathBuf::from(env::var_os("VCPKG_ROOT").ok_or("missing VCPKG_ROOT")?);
            let provider = version(
                Command::new(root.join("vcpkg.exe"))
                    .args(["list", "libheif"])
                    .output()?,
            )?;
            if !provider.starts_with("libheif") {
                return Err("vcpkg has no installed libheif provider".into());
            }
            provider
        }
        "system" => version(
            Command::new("pkg-config")
                .args(["--modversion", "libheif"])
                .output()?,
        )?,
        _ => return Err(format!("unknown native provider: {provider}").into()),
    };
    println!("{native}");
    Ok(())
}
