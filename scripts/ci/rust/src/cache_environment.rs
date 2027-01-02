#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

fn version(
    program: impl AsRef<OsStr>,
    args: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new(program.as_ref())
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "{:?} version query failed: {}",
            program.as_ref(),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let stdout = String::from_utf8(output.stdout)?;
    let version = stdout.trim();
    if version.is_empty() {
        return Err("native provider version is empty".into());
    }
    Ok(version.to_owned())
}

fn host_abi() -> Result<String, Box<dyn std::error::Error>> {
    match env::consts::OS {
        "linux" => Ok([
            version("cc", &["--version"])?
                .lines()
                .next()
                .expect("the compiler returned a version")
                .to_owned(),
            version("ld", &["-v"])?,
            version("getconf", &["GNU_LIBC_VERSION"])?,
            version(
                "dpkg-query",
                &[
                    "-W",
                    "-f=${binary:Package}=${Version}\n",
                    "libheif-dev",
                    "libheif-plugin-x265",
                    "libheif-plugin-libde265",
                ],
            )
            .unwrap_or_default(),
        ]
        .join(" | ")),
        "macos" => Ok([
            version("sw_vers", &["-buildVersion"])?,
            version("xcodebuild", &["-version"])?,
            version("xcrun", &["--sdk", "macosx", "--show-sdk-version"])?,
        ]
        .join(" | ")),
        // The Windows image also selects the MSVC toolset used by vcpkg/cmake.
        "windows" => Ok(env::var("ImageVersion").unwrap_or_default()),
        other => Err(format!("unsupported CI host: {other}").into()),
    }
}

pub fn run(args: impl IntoIterator<Item = String>) -> Result<String, Box<dyn std::error::Error>> {
    let provider = args
        .into_iter()
        .next()
        .ok_or("a native provider is required")?;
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
            let provider = version(root.join("vcpkg.exe"), &["list", "libheif"])?;
            if !provider.starts_with("libheif") {
                return Err("vcpkg has no installed libheif provider".into());
            }
            provider
        }
        "system" => version("pkg-config", &["--modversion", "libheif"])?,
        _ => return Err(format!("unknown native provider: {provider}").into()),
    };
    let facts = format!("{native} | {}", host_abi()?);
    Ok(facts.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    match run(args) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("cache-environment: {error}");
            ExitCode::FAILURE
        }
    }
}
