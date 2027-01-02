#![forbid(unsafe_code)]

//! Exact-key native HEVC dependency prefix cache sealer & fail-closed verifier.
//!
//! Preserves every build artifact needed by downstream `stage`/`audit`/Cargo
//! compilation (`prefix/`, `sources/*.tar.gz`, upstream license files under
//! `src/<pkg>/`, `build/libheif/CMakeCache.txt`, `build/x265-8/CMakeCache.txt`,
//! and `native-dependencies.json`) while pruning intermediate `.o`/`.obj`/C++
//! build trees so the cache stays small (~20–35 MiB) and restores in seconds.
//!
//! On every cache hit, `verify` fails closed unless:
//! 1. `native-dependencies.json` matches the repo manifest byte-for-byte.
//! 2. All 4 pinned upstream tarballs in `sources/` match manifest SHA-256s.
//! 3. `build/libheif/CMakeCache.txt` satisfies all 6 `REQUIRED_HEIF_CMAKE_INVARIANTS`.
//! 4. Every file recorded in `native-prefix-manifest.json` exists, has no
//!    unexpected path traversal, and matches its sealed SHA-256 digest.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::json::{self, obj, JsonValue};
use crate::sha256::digest_file_hex;

pub const REQUIRED_HEIF_CMAKE_INVARIANTS: [&str; 6] = [
    "ENABLE_PLUGIN_LOADING:BOOL=OFF",
    "WITH_LIBDE265:BOOL=ON",
    "WITH_X265:BOOL=ON",
    "WITH_LIBSHARPYUV:BOOL=ON",
    "WITH_LIBDE265_PLUGIN:BOOL=OFF",
    "WITH_X265_PLUGIN:BOOL=OFF",
];

const SEAL_MANIFEST_NAME: &str = "native-prefix-manifest.json";
const SEAL_SCHEMA_VERSION: i64 = 1;

fn is_license_filename(name: &str) -> bool {
    name.starts_with("COPYING")
        || name.starts_with("LICENSE")
        || name == "PATENTS"
        || name == "AUTHORS"
}

fn verify_heif_cmake_invariants(cmake_cache: &Path) -> Result<(), String> {
    let text = fs::read_to_string(cmake_cache)
        .map_err(|e| format!("cannot read {}: {e}", cmake_cache.display()))?;
    for required in REQUIRED_HEIF_CMAKE_INVARIANTS {
        if !text.contains(required) {
            return Err(format!("missing libheif CMake build invariant: {required}"));
        }
    }
    Ok(())
}

fn collect_relative_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            // Skip symlinks during file hashing (Linux libheif.so -> libheif.so.1);
            // symlinks inside prefix/lib are still preserved on disk.
            continue;
        }
        if meta.is_dir() {
            collect_relative_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_path_buf();
            out.push(rel);
        }
    }
    Ok(())
}

fn rel_posix(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(seg) => {
                let text = seg
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 path in native cache: {}", path.display()))?;
                parts.push(text);
            }
            _ => {
                return Err(format!(
                    "unsafe relative path in native cache: {}",
                    path.display()
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("empty relative path in native cache".into());
    }
    Ok(parts.join("/"))
}

fn parse_manifest_packages(manifest_path: &Path) -> Result<Vec<(String, String, String)>, String> {
    let text = fs::read_to_string(manifest_path)
        .map_err(|e| format!("cannot read manifest {}: {e}", manifest_path.display()))?;
    let parsed = json::parse(&text)?;
    let packages = parsed
        .get("packages")
        .and_then(JsonValue::as_object)
        .ok_or("native-dependencies.json missing 'packages' object")?;
    let mut out = Vec::new();
    for (name, spec) in packages {
        let url = spec
            .get("url")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("package {name} missing url"))?;
        let sha = spec
            .get("sha256")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("package {name} missing sha256"))?;
        let archive_name = url
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("package {name} url has no filename"))?;
        out.push((name.clone(), archive_name.to_owned(), sha.to_owned()));
    }
    if out.is_empty() {
        return Err("native-dependencies.json has no packages".into());
    }
    Ok(out)
}

fn prune_unneeded_build_trees(work: &Path, package_names: &[String]) -> Result<(), String> {
    // Prune work/build/* except build/libheif/CMakeCache.txt and build/x265-8/CMakeCache.txt
    let build_dir = work.join("build");
    if build_dir.is_dir() {
        let keep_libheif = build_dir.join("libheif").join("CMakeCache.txt");
        let keep_x265 = build_dir.join("x265-8").join("CMakeCache.txt");
        let libheif_bytes = fs::read(&keep_libheif)
            .map_err(|e| format!("missing {}: {e}", keep_libheif.display()))?;
        let x265_bytes = fs::read(&keep_x265).ok();
        fs::remove_dir_all(&build_dir)
            .map_err(|e| format!("cannot prune {}: {e}", build_dir.display()))?;
        fs::create_dir_all(build_dir.join("libheif")).map_err(|e| e.to_string())?;
        fs::write(&keep_libheif, libheif_bytes).map_err(|e| e.to_string())?;
        if let Some(bytes) = x265_bytes {
            fs::create_dir_all(build_dir.join("x265-8")).map_err(|e| e.to_string())?;
            fs::write(&keep_x265, bytes).map_err(|e| e.to_string())?;
        }
    }

    // Prune work/src/<pkg>/* except top-level upstream license notice files needed by stage_native_licenses_and_sources.
    let src_dir = work.join("src");
    if src_dir.is_dir() {
        for name in package_names {
            let pkg_dir = src_dir.join(name);
            if !pkg_dir.is_dir() {
                return Err(format!(
                    "missing extracted source directory: {}",
                    pkg_dir.display()
                ));
            }
            let mut retained = Vec::new();
            for entry in fs::read_dir(&pkg_dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                if path.is_file() {
                    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                        if is_license_filename(fname) {
                            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                            retained.push((fname.to_owned(), bytes));
                        }
                    }
                }
            }
            if retained.is_empty() {
                return Err(format!(
                    "no upstream license files found in {}",
                    pkg_dir.display()
                ));
            }
            fs::remove_dir_all(&pkg_dir).map_err(|e| e.to_string())?;
            fs::create_dir_all(&pkg_dir).map_err(|e| e.to_string())?;
            for (fname, bytes) in retained {
                fs::write(pkg_dir.join(fname), bytes).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

pub fn seal(work: &Path, platform: &str, repo_manifest: &Path) -> Result<(), String> {
    if !matches!(platform, "linux" | "windows" | "macos") {
        return Err(format!("unsupported platform '{platform}'"));
    }
    let packages = parse_manifest_packages(repo_manifest)?;
    let work_manifest = work.join("native-dependencies.json");
    let repo_bytes = fs::read(repo_manifest)
        .map_err(|e| format!("cannot read {}: {e}", repo_manifest.display()))?;
    let work_bytes = fs::read(&work_manifest)
        .map_err(|e| format!("cannot read {}: {e}", work_manifest.display()))?;
    if repo_bytes != work_bytes {
        return Err("work/native-dependencies.json differs from repository manifest".into());
    }

    let cmake_cache = work.join("build").join("libheif").join("CMakeCache.txt");
    verify_heif_cmake_invariants(&cmake_cache)?;

    // Verify all pinned tarballs before sealing.
    for (name, archive, expected_sha) in &packages {
        let archive_path = work.join("sources").join(archive);
        let actual = digest_file_hex(&archive_path)
            .map_err(|e| format!("cannot hash source archive {}: {e}", archive_path.display()))?;
        if actual != *expected_sha {
            return Err(format!(
                "source archive SHA-256 mismatch for {name}: expected {expected_sha}, got {actual}"
            ));
        }
    }

    let names: Vec<String> = packages.iter().map(|(n, _, _)| n.clone()).collect();
    prune_unneeded_build_trees(work, &names)?;

    let mut rel_files = Vec::new();
    for subdir in ["prefix", "sources", "src", "build"] {
        collect_relative_files(work, &work.join(subdir), &mut rel_files)?;
    }
    rel_files.push(PathBuf::from("native-dependencies.json"));
    rel_files.sort();
    rel_files.dedup();

    let mut file_hashes = BTreeMap::new();
    for rel in &rel_files {
        let key = rel_posix(rel)?;
        let sha = digest_file_hex(&work.join(rel))
            .map_err(|e| format!("cannot hash {}: {e}", rel.display()))?;
        file_hashes.insert(key, JsonValue::String(sha));
    }

    let seal_doc = obj([
        ("schema_version", JsonValue::Int(SEAL_SCHEMA_VERSION)),
        ("platform", JsonValue::String(platform.to_owned())),
        (
            "manifest_sha256",
            JsonValue::String(crate::sha256::digest_bytes_hex(&repo_bytes)),
        ),
        ("file_count", JsonValue::Int(file_hashes.len() as i64)),
        ("files", JsonValue::Object(file_hashes)),
    ]);

    let seal_path = work.join(SEAL_MANIFEST_NAME);
    fs::write(&seal_path, seal_doc.to_pretty_string())
        .map_err(|e| format!("cannot write {}: {e}", seal_path.display()))?;
    println!(
        "PASS sealed native cache ({platform}, {} verified files): {}",
        rel_files.len(),
        seal_path.display()
    );
    Ok(())
}

pub fn verify(work: &Path, platform: &str, repo_manifest: &Path) -> Result<(), String> {
    let seal_path = work.join(SEAL_MANIFEST_NAME);
    let seal_text = fs::read_to_string(&seal_path).map_err(|e| {
        format!(
            "native cache seal manifest missing ({}): {e}",
            seal_path.display()
        )
    })?;
    let seal_doc = json::parse(&seal_text)?;

    if seal_doc.get("schema_version").and_then(JsonValue::as_i64) != Some(SEAL_SCHEMA_VERSION) {
        return Err("unsupported native cache seal schema_version".into());
    }
    if seal_doc.get("platform").and_then(JsonValue::as_str) != Some(platform) {
        return Err(format!(
            "native cache platform mismatch (expected {platform})"
        ));
    }

    let repo_bytes = fs::read(repo_manifest)
        .map_err(|e| format!("cannot read {}: {e}", repo_manifest.display()))?;
    let expected_manifest_sha = crate::sha256::digest_bytes_hex(&repo_bytes);
    if seal_doc.get("manifest_sha256").and_then(JsonValue::as_str)
        != Some(expected_manifest_sha.as_str())
    {
        return Err(
            "native cache manifest_sha256 does not match current native-dependencies.json".into(),
        );
    }

    let work_manifest_bytes = fs::read(work.join("native-dependencies.json"))
        .map_err(|e| format!("cannot read cached native-dependencies.json: {e}"))?;
    if work_manifest_bytes != repo_bytes {
        return Err("cached native-dependencies.json differs from repository manifest".into());
    }

    let cmake_cache = work.join("build").join("libheif").join("CMakeCache.txt");
    verify_heif_cmake_invariants(&cmake_cache)?;

    let packages = parse_manifest_packages(repo_manifest)?;
    for (name, archive, expected_sha) in &packages {
        let archive_path = work.join("sources").join(archive);
        let actual = digest_file_hex(&archive_path)
            .map_err(|e| format!("missing cached tarball for {name}: {e}"))?;
        if actual != *expected_sha {
            return Err(format!("cached tarball SHA-256 mismatch for {name}"));
        }
        let pkg_license_dir = work.join("src").join(name);
        let has_license = fs::read_dir(&pkg_license_dir)
            .map_err(|e| format!("missing cached license dir for {name}: {e}"))?
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry.path().is_file()
                    && entry.file_name().to_str().is_some_and(is_license_filename)
            });
        if !has_license {
            return Err(format!("cached license notice missing for {name}"));
        }
    }

    let files = seal_doc
        .get("files")
        .and_then(JsonValue::as_object)
        .ok_or("native cache seal missing 'files' map")?;
    if files.is_empty() {
        return Err("native cache seal has no recorded files".into());
    }

    for (rel_str, expected_val) in files {
        let expected_sha = expected_val
            .as_str()
            .ok_or_else(|| format!("non-string hash for {rel_str}"))?;
        if rel_str.starts_with('/') || rel_str.contains("..") || rel_str.contains('\\') {
            return Err(format!("unsafe path in native cache seal: {rel_str}"));
        }
        let mut target = work.to_path_buf();
        for seg in rel_str.split('/') {
            target.push(seg);
        }
        let actual_sha = digest_file_hex(&target)
            .map_err(|e| format!("missing or unreadable cached file {rel_str}: {e}"))?;
        if actual_sha != expected_sha {
            return Err(format!(
                "SHA-256 mismatch for cached native file {rel_str}: expected {expected_sha}, got {actual_sha}"
            ));
        }
    }

    // Confirm no extra unsealed regular files exist inside prefix/ or sources/.
    let mut on_disk = Vec::new();
    for subdir in ["prefix", "sources", "src", "build"] {
        collect_relative_files(work, &work.join(subdir), &mut on_disk)?;
    }
    for rel in on_disk {
        let key = rel_posix(&rel)?;
        if !files.contains_key(&key) {
            return Err(format!("unexpected unsealed file in native cache: {key}"));
        }
    }

    println!(
        "PASS verified native cache ({platform}, {} files, all CMake invariants & SHA-256s intact)",
        files.len()
    );
    Ok(())
}

pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let mut iter = args.into_iter();
    let Some(action) = iter.next() else {
        eprintln!("usage: xdremux-ci native-cache <seal|verify> --work <dir> --platform <linux|windows|macos> [--manifest <path>]");
        return ExitCode::from(2);
    };
    let mut work: Option<PathBuf> = None;
    let mut platform: Option<String> = None;
    let mut manifest = PathBuf::from("scripts/distribution/native-dependencies.json");
    while let Some(flag) = iter.next() {
        let Some(val) = iter.next() else {
            eprintln!("native-cache: {flag} requires a value");
            return ExitCode::from(2);
        };
        match flag.as_str() {
            "--work" => work = Some(PathBuf::from(val)),
            "--platform" => platform = Some(val),
            "--manifest" => manifest = PathBuf::from(val),
            other => {
                eprintln!("native-cache: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(work), Some(platform)) = (work, platform) else {
        eprintln!("native-cache: --work and --platform are required");
        return ExitCode::from(2);
    };
    let result = match action.as_str() {
        "seal" => seal(&work, &platform, &manifest),
        "verify" => verify(&work, &platform, &manifest),
        other => Err(format!("unknown native-cache subcommand '{other}'")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("native-cache {action} failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256::digest_bytes_hex;

    fn make_fake_native_work(root: &Path) -> (PathBuf, PathBuf) {
        let manifest_path = root.join("repo-manifest.json");
        let work = root.join("work");
        let tar_bytes = b"fake-tarball-payload";
        let tar_sha = digest_bytes_hex(tar_bytes);
        let manifest = format!(
            r#"{{
  "schema_version": 1,
  "packages": {{
    "libheif": {{
      "version": "1.23.4",
      "url": "https://example.invalid/libheif-1.23.4.tar.gz",
      "sha256": "{tar_sha}",
      "license": "LGPL-3.0-or-later"
    }}
  }}
}}
"#
        );
        fs::write(&manifest_path, &manifest).unwrap();
        fs::create_dir_all(work.join("prefix/lib")).unwrap();
        fs::create_dir_all(work.join("sources")).unwrap();
        fs::create_dir_all(work.join("src/libheif/nested")).unwrap();
        fs::create_dir_all(work.join("build/libheif/objs")).unwrap();
        fs::write(work.join("native-dependencies.json"), &manifest).unwrap();
        fs::write(work.join("prefix/lib/libheif.so"), b"elf-payload").unwrap();
        fs::write(work.join("sources/libheif-1.23.4.tar.gz"), tar_bytes).unwrap();
        fs::write(work.join("src/libheif/COPYING"), b"LGPL text").unwrap();
        fs::write(work.join("src/libheif/nested/big.cc"), b"prune me").unwrap();
        fs::write(work.join("build/libheif/objs/a.o"), b"prune obj").unwrap();
        fs::write(
            work.join("build/libheif/CMakeCache.txt"),
            REQUIRED_HEIF_CMAKE_INVARIANTS.join("\n") + "\n",
        )
        .unwrap();
        (work, manifest_path)
    }

    #[test]
    fn seal_prunes_build_junk_and_verify_rejects_one_byte_tamper() {
        let root =
            std::env::temp_dir().join(format!("xdremux-native-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (work, manifest) = make_fake_native_work(&root);

        seal(&work, "linux", &manifest).expect("seal must pass");
        assert!(!work.join("build/libheif/objs/a.o").exists());
        assert!(!work.join("src/libheif/nested/big.cc").exists());
        assert!(work.join("src/libheif/COPYING").is_file());
        verify(&work, "linux", &manifest).expect("freshly sealed cache must verify");

        // Wrong platform fails closed.
        assert!(verify(&work, "windows", &manifest).is_err());

        // 1-byte tamper in cached shared library fails closed.
        let lib = work.join("prefix/lib/libheif.so");
        let mut bytes = fs::read(&lib).unwrap();
        bytes[0] ^= 0xff;
        fs::write(&lib, &bytes).unwrap();
        let err = verify(&work, "linux", &manifest).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");

        // Restore library, then inject an extra unsealed file -> fails closed.
        bytes[0] ^= 0xff;
        fs::write(&lib, &bytes).unwrap();
        verify(&work, "linux", &manifest).unwrap();
        fs::write(work.join("prefix/lib/evil.so"), b"extra").unwrap();
        let err2 = verify(&work, "linux", &manifest).unwrap_err();
        assert!(err2.contains("unsealed"), "{err2}");

        let _ = fs::remove_dir_all(&root);
    }
}
