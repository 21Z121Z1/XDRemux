#![forbid(unsafe_code)]

//! Portable CI verification subcommands (`cli-smoke`, `conformance`, `motion-fixtures`).
//!
//! Replaces 12 serial bash scripts under `scripts/validation/` with prebuilt-binary,
//! parallel pure-Rust checks that execute with zero redundant `cargo run` spawns.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::repository_root;
use crate::json::{self, JsonValue};
use crate::process::{default_jobs, output_tail, parse_jobs, run_checked};
use crate::sha256::digest_file_hex;

fn temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = env::var_os("RUNNER_TEMP")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = base.join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

fn target_debug_bin(repo: &Path, name: &str) -> PathBuf {
    let target_dir = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"));
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    target_dir.join("debug").join(filename)
}

fn target_debug_example(repo: &Path, name: &str) -> PathBuf {
    let target_dir = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("target"));
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    target_dir.join("debug").join("examples").join(filename)
}

fn build_synthetic_motion_jpeg() -> Vec<u8> {
    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + 8);
        out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    let mut mvhd = vec![0u8; 12];
    mvhd.extend_from_slice(&1000_u32.to_be_bytes());
    mvhd.extend_from_slice(&2000_u32.to_be_bytes());
    mvhd.extend_from_slice(&[0u8; 80]);

    let mut tkhd = vec![0u8; 12];
    tkhd.extend_from_slice(&1_u32.to_be_bytes());
    tkhd.extend_from_slice(&[0u8; 68]);

    let mut mdhd = vec![0u8; 12];
    mdhd.extend_from_slice(&1000_u32.to_be_bytes());
    mdhd.extend_from_slice(&2000_u32.to_be_bytes());
    mdhd.extend_from_slice(&[0u8; 4]);

    let mut hdlr = vec![0u8; 8];
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0u8; 12]);

    let mut mdia_payload = mp4_box(b"mdhd", &mdhd);
    mdia_payload.extend_from_slice(&mp4_box(b"hdlr", &hdlr));
    let mut trak_payload = mp4_box(b"tkhd", &tkhd);
    trak_payload.extend_from_slice(&mp4_box(b"mdia", &mdia_payload));

    let mut moov_payload = mp4_box(b"mvhd", &mvhd);
    moov_payload.extend_from_slice(&mp4_box(b"trak", &trak_payload));

    let mut video = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00");
    video.extend_from_slice(&mp4_box(b"moov", &moov_payload));
    video.extend_from_slice(&mp4_box(b"mdat", &[]));

    let xmp = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:Camera="http://ns.google.com/photos/1.0/camera/" xmlns:Container="http://ns.google.com/photos/1.0/container/" xmlns:Item="http://ns.google.com/photos/1.0/container/item/" Camera:MotionPhoto="1" Camera:MotionPhotoVersion="1" Camera:MotionPhotoPresentationTimestampUs="1417000"><Container:Directory><rdf:Seq><rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="image/jpeg" Item:Semantic="Primary" Item:Length="0" Item:Padding="0"/></rdf:li><rdf:li rdf:parseType="Resource"><Container:Item Item:Mime="video/mp4" Item:Semantic="MotionPhoto" Item:Length="{}" Item:Padding="0"/></rdf:li></rdf:Seq></Container:Directory></rdf:Description></rdf:RDF></x:xmpmeta>"#,
        video.len()
    );
    let mut packet = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    packet.extend_from_slice(xmp.as_bytes());
    let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
    out.extend_from_slice(&((packet.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&packet);
    out.extend_from_slice(&[0xff, 0xd9]);
    out.extend_from_slice(&video);
    out
}

pub fn run_cli_smoke(
    cli_override: Option<&Path>,
    dev_cli_override: Option<&Path>,
) -> Result<(), String> {
    let repo = repository_root()?;
    let cli = cli_override
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_CLI").map(PathBuf::from))
        .unwrap_or_else(|| target_debug_bin(&repo, "xdremux"));
    let dev_cli = dev_cli_override
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_DEV_CLI").map(PathBuf::from))
        .unwrap_or_else(|| target_debug_bin(&repo, "xdremux-dev"));
    let env_map = BTreeMap::new();

    if !cli.is_file() || !dev_cli.is_file() {
        run_checked(
            "cargo",
            &["build", "--locked", "-p", "xdremux-cli"],
            &repo,
            &env_map,
            Some(Duration::from_secs(900)),
        )?;
    }
    let cli_s = cli.to_string_lossy().into_owned();
    let dev_s = dev_cli.to_string_lossy().into_owned();

    let work = temp_dir("xdremux-cli-smoke")?;
    let res = (|| -> Result<(), String> {
        // 1. Synthetic Motion Photo inspection
        let fixture = work.join("motion.jpg");
        fs::write(&fixture, build_synthetic_motion_jpeg()).map_err(|e| e.to_string())?;
        let inspect = run_checked(
            &dev_s,
            &["inspect", fixture.to_string_lossy().as_ref(), "--json"],
            &repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?;
        let report = json::parse(&inspect.stdout)?;
        if report.get("schema_version").and_then(JsonValue::as_i64) != Some(1)
            || report.get("kind").and_then(JsonValue::as_str) != Some("motion-photo")
            || report.get("source_kind").and_then(JsonValue::as_str) != Some("androidMotionPhotoV1")
            || report
                .get("presentation_timestamp_us")
                .and_then(JsonValue::as_i64)
                != Some(1_417_000)
            || report.get("stream_count").and_then(JsonValue::as_i64) != Some(1)
            || report
                .get("video")
                .and_then(|v| v.get("length"))
                .and_then(JsonValue::as_i64)
                .unwrap_or(0)
                <= 0
        {
            return Err(format!(
                "unexpected synthetic Motion Photo inspect output: {}",
                inspect.stdout
            ));
        }

        // 2. Categorize dry-run
        let cat_input = work.join("portrait.heic");
        let cat_output = work.join("categorized");
        fs::write(&cat_input, b"synthetic metadata Oplus_16 payload").map_err(|e| e.to_string())?;
        let cat = run_checked(
            &cli_s,
            &[
                "categorize",
                cat_input.to_string_lossy().as_ref(),
                "-o",
                cat_output.to_string_lossy().as_ref(),
                "--dry-run",
                "--json",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?;
        let cat_json = json::parse(&cat.stdout)?;
        let mode = cat_json
            .get("items")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|i| i.get("classification"))
            .and_then(|c| c.get("primary_capture_mode"))
            .and_then(JsonValue::as_str);
        if cat_json.get("schema_version").and_then(JsonValue::as_i64) != Some(1)
            || cat_json.get("command").and_then(JsonValue::as_str) != Some("categorize")
            || cat_json.get("processed").and_then(JsonValue::as_i64) != Some(1)
            || cat_json.get("dry_run").and_then(JsonValue::as_i64) != Some(1)
            || cat_json.get("failed").and_then(JsonValue::as_i64) != Some(0)
            || mode != Some("portrait")
            || cat_output.exists()
        {
            return Err(format!(
                "unexpected categorize dry-run output: {}",
                cat.stdout
            ));
        }

        // 3. Public & dev --help contracts
        let root_help = run_checked(
            &cli_s,
            &["--help"],
            &repo,
            &env_map,
            Some(Duration::from_secs(30)),
        )?
        .stdout;
        for req in ["convert", "hdr-look", "categorize", "models"] {
            if !root_help.contains(req) {
                return Err(format!("public xdremux --help missing '{req}'"));
            }
        }
        for removed in [
            "batch",
            "inspect",
            "validate",
            "reconstruct-styles",
            "dng-styles",
        ] {
            if root_help.contains(removed) {
                return Err(format!(
                    "removed subcommand '{removed}' leaked into public xdremux --help"
                ));
            }
        }

        for (sub, needle) in [
            ("inspect", "Inspect one input"),
            ("validate", "Validate one canonical output"),
            ("validate", "--json"),
            ("reconstruct-styles", "--display-headroom"),
        ] {
            let out = run_checked(
                &dev_s,
                &[sub, "--help"],
                &repo,
                &env_map,
                Some(Duration::from_secs(30)),
            )?
            .stdout;
            if !out.contains(needle) {
                return Err(format!("xdremux-dev {sub} --help missing '{needle}'"));
            }
        }

        let convert_help = run_checked(
            &cli_s,
            &["convert", "--help"],
            &repo,
            &env_map,
            Some(Duration::from_secs(30)),
        )?
        .stdout;
        for req in [
            "<INPUT>...",
            "--output <PATH>",
            "--in-place",
            "--recursive",
            "--target <TARGET>",
            "--motion-format <FORMAT>",
            "--apple <FEATURES>",
            "--jobs <N>",
            "--resume",
            "--categorize",
            "--yes",
            "--json",
        ] {
            if !convert_help.contains(req) {
                return Err(format!("xdremux convert --help missing '{req}'"));
            }
        }
        for forbidden in [
            "--family",
            "--oppo-compat",
            "--oppo-camera-tail",
            "--input-processing",
            "--tmap-format",
            "--oppo-compatible",
            "--live-photo-output",
            "--motion-target",
            "--skip-existing",
            "--checkpoint",
            "--hdr-profile",
            "--jpeg-registered-metadata",
        ] {
            if convert_help.contains(forbidden) {
                return Err(format!(
                    "removed option '{forbidden}' leaked into convert --help"
                ));
            }
        }

        let cat_help = run_checked(
            &cli_s,
            &["categorize", "--help"],
            &repo,
            &env_map,
            Some(Duration::from_secs(30)),
        )?
        .stdout;
        for req in [
            "Classify photo assets",
            "--output <DIR>",
            "--recursive",
            "--dry-run",
        ] {
            if !cat_help.contains(req) {
                return Err(format!("xdremux categorize --help missing '{req}'"));
            }
        }

        let hdr_help = run_checked(
            &cli_s,
            &["hdr-look", "--help"],
            &repo,
            &env_map,
            Some(Duration::from_secs(30)),
        )?
        .stdout;
        for req in [
            "--de-ltm",
            "--no-de-ltm",
            "--hdr-upconvert",
            "--no-hdr-upconvert",
            "--output <DIR>",
            "--recursive",
            "--motion-format <pair|pvt>",
            "--dry-run",
            "--json",
        ] {
            if !hdr_help.contains(req) {
                return Err(format!("xdremux hdr-look --help missing '{req}'"));
            }
        }
        for forbidden in [
            "--max-edge",
            "--headroom",
            "--output-dir",
            "--live-photo-output",
        ] {
            if hdr_help.contains(forbidden) {
                return Err(format!(
                    "removed option '{forbidden}' leaked into hdr-look --help"
                ));
            }
        }

        // 4. Exercise public OPPO Gallery intent through --target oppo.
        let oppo_src = repo.join("fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic");
        let oppo_out = work.join("oppo-compatible.heic");
        run_checked(
            &cli_s,
            &[
                "convert",
                oppo_src.to_string_lossy().as_ref(),
                "-o",
                oppo_out.to_string_lossy().as_ref(),
                "--target",
                "oppo",
            ],
            &repo,
            &env_map,
            Some(Duration::from_secs(120)),
        )?;
        run_checked(
            &dev_s,
            &["validate", oppo_out.to_string_lossy().as_ref()],
            &repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?;
        println!("PASS canonical Rust CLI smoke, help surface, and --target oppo");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    res
}

pub fn run_conformance(
    include_engine_vectors: bool,
    only_engine_vectors: bool,
) -> Result<(), String> {
    let repo = repository_root()?;
    let env_map = BTreeMap::new();

    if only_engine_vectors {
        return run_engine_plan_vectors(&repo);
    }

    // Build all conformance binaries in ONE cargo build invocation.
    run_checked(
        "cargo",
        &[
            "build",
            "--locked",
            "-p",
            "xdremux-container",
            "--bin",
            "xdremux-container-extract",
            "-p",
            "xdremux-format",
            "--bin",
            "xdremux-format-inspect",
            "--bin",
            "xdremux-format-vectors",
            "-p",
            "xdremux-hdr",
            "--bin",
            "xdremux-hdr-vectors",
            "--bin",
            "xdremux-gainmap-vectors",
            "-p",
            "xdremux-heif",
            "--example",
            "heif_conformance",
            "-p",
            "xdremux-metadata",
            "--bins",
            "-p",
            "xdremux-motion-photo",
            "--example",
            "motion_photo_conformance",
            "--example",
            "payload_conformance",
            "-p",
            "xdremux-engine",
            "--bin",
            "xdremux-engine-vectors",
        ],
        &repo,
        &env_map,
        Some(Duration::from_secs(1200)),
    )?;

    let work = temp_dir("xdremux-conformance")?;
    let res = thread::scope(|scope| {
        let r = &repo;
        let w = &work;
        let t_container = scope.spawn(move || check_container_conformance(r, w));
        let t_format = scope.spawn(move || check_format_conformance(r));
        let t_format_vec = scope.spawn(move || check_format_constructor_conformance(r));
        let t_hdr_edr = scope.spawn(move || check_hdr_edr_conformance(r));
        let t_hdr_gm = scope.spawn(move || check_hdr_gainmap_conformance(r));
        let t_meta = scope.spawn(move || check_metadata_conformance(r));
        let t_mp = scope.spawn(move || check_motion_photo_conformance(r, w));
        let t_eng = scope.spawn(move || {
            if include_engine_vectors {
                run_engine_plan_vectors(r)
            } else {
                Ok(())
            }
        });
        for handle in [
            t_container,
            t_format,
            t_format_vec,
            t_hdr_edr,
            t_hdr_gm,
            t_meta,
            t_mp,
            t_eng,
        ] {
            handle
                .join()
                .map_err(|_| "conformance thread panicked".to_owned())??;
        }
        Ok::<(), String>(())
    });
    let _ = fs::remove_dir_all(&work);
    res?;
    println!("PASS all Rust component conformance suites");
    Ok(())
}

fn run_engine_plan_vectors(repo: &Path) -> Result<(), String> {
    let bin = target_debug_bin(repo, "xdremux-engine-vectors");
    let env_map = BTreeMap::new();
    if !bin.is_file() {
        run_checked(
            "cargo",
            &[
                "build",
                "--locked",
                "-p",
                "xdremux-engine",
                "--bin",
                "xdremux-engine-vectors",
            ],
            repo,
            &env_map,
            Some(Duration::from_secs(600)),
        )?;
    }
    let out = run_checked(
        bin.to_string_lossy().as_ref(),
        &[],
        repo,
        &env_map,
        Some(Duration::from_secs(60)),
    )?
    .stdout;
    for exact in [
        "standard-rgb420|output=Standard|chroma=Yuv444|depth=8",
        "oppo-mono|output=OppoGallery|channels=Rgb|chroma=Yuv420|depth=8",
        "missing-decoder|missing required operation capabilities: RasterDecoder(Jpeg)",
        "missing-styles|missing required operation capabilities: PhotographicStylesAdapter",
    ] {
        if !out.lines().any(|l| l == exact) {
            return Err(format!("engine plan vectors missing exact line: {exact}"));
        }
    }
    for sub in [
        "reject-444-to-420|no encoder capability preserves Gain Map layout GainMapCodecLayout { chroma: Yuv444",
        "reject-10-to-8|no encoder capability preserves Gain Map layout GainMapCodecLayout { chroma: Yuv444, luma_bit_depth: 10",
    ] {
        if !out.contains(sub) {
            return Err(format!("engine plan vectors missing substring: {sub}"));
        }
    }
    println!("PASS Rust product-intent planner vectors");
    Ok(())
}

fn check_container_conformance(repo: &Path, work: &Path) -> Result<(), String> {
    let oracle = target_debug_bin(repo, "xdremux-container-extract");
    let env_map = BTreeMap::new();
    for rel in [
        "fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic",
        "fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-01.heic",
        "fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic",
    ] {
        let fixture = repo.join(rel);
        let snap = work.join("container").join(fixture.file_name().unwrap());
        run_checked(
            oracle.to_string_lossy().as_ref(),
            &[
                fixture.to_string_lossy().as_ref(),
                snap.to_string_lossy().as_ref(),
            ],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?;
        let summary = fs::read_to_string(snap.join("summary.tsv")).map_err(|e| e.to_string())?;
        for prefix in ["mode\t", "manifest\t", "entry\t"] {
            if !summary.lines().any(|l| l.starts_with(prefix)) {
                return Err(format!("container snapshot missing {prefix} for {rel}"));
            }
        }
    }
    println!("PASS Rust container conformance (3 fixtures)");
    Ok(())
}

fn check_format_conformance(repo: &Path) -> Result<(), String> {
    let inspector = target_debug_bin(repo, "xdremux-format-inspect");
    let env_map = BTreeMap::new();
    for rel in [
        "fixtures/motion-photo/samsung/heif-ultrahdr-01.heic",
        "fixtures/motion-photo/samsung/heif-ultrahdr-02.heic",
    ] {
        let out = run_checked(
            inspector.to_string_lossy().as_ref(),
            &[rel],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout;
        for req in [
            "box\t66747970",
            "box\t6d657461",
            "box\t6d646174",
            "primary\t",
            "iloc\t",
            "iinf\t",
            "ipma\t",
            "property\t",
        ] {
            if !out.contains(req) {
                return Err(format!("format conformance missing {req} for {rel}"));
            }
        }
    }
    println!("PASS Rust format conformance (2 fixtures)");
    Ok(())
}

fn check_format_constructor_conformance(repo: &Path) -> Result<(), String> {
    let bin = target_debug_bin(repo, "xdremux-format-vectors");
    let out = run_checked(
        bin.to_string_lossy().as_ref(),
        &[],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(60)),
    )?
    .stdout;
    let expected = [
        "pitm-v0",
        "pitm-v1",
        "infe-v2",
        "iinf-v0",
        "iinf-v1",
        "iloc-v1-44",
        "ipma-v0-narrow",
        "ipma-v1-wide",
        "iref-v0",
        "iref-v1",
        "ispe",
        "irot",
    ];
    for name in expected {
        let needle = format!("vector\t{name}\t");
        if !out.lines().any(|l| l.starts_with(&needle)) {
            return Err(format!("format constructor vector missing: {name}"));
        }
    }
    println!("PASS Rust constructor byte conformance (12 vectors)");
    Ok(())
}

fn check_hdr_edr_conformance(repo: &Path) -> Result<(), String> {
    let bin = target_debug_bin(repo, "xdremux-hdr-vectors");
    let out = run_checked(
        bin.to_string_lossy().as_ref(),
        &["tests/fixtures/hdr_edr_cases.tsv"],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(60)),
    )?
    .stdout;
    let resolve = out.lines().filter(|l| l.starts_with("resolve")).count();
    let knee = out.lines().filter(|l| l.starts_with("knee")).count();
    if resolve != 17 || knee != 8 {
        return Err(format!(
            "unexpected EDR vector coverage: resolve={resolve} knee={knee}"
        ));
    }
    println!("PASS Rust EDR vectors: resolve={resolve} knee={knee}");
    Ok(())
}

fn check_hdr_gainmap_conformance(repo: &Path) -> Result<(), String> {
    let bin = target_debug_bin(repo, "xdremux-gainmap-vectors");
    let out = run_checked(
        bin.to_string_lossy().as_ref(),
        &["tests/fixtures/hdr_edr_cases.tsv"],
        repo,
        &BTreeMap::new(),
        Some(Duration::from_secs(60)),
    )?
    .stdout;
    let cases = out.lines().filter(|l| l.starts_with("gainmap")).count();
    if cases != 3 {
        return Err(format!(
            "unexpected gain map vector coverage: cases={cases}"
        ));
    }
    println!("PASS Rust gain map vectors: cases={cases} exhaustive-byte-domain=512");
    Ok(())
}

fn check_metadata_conformance(repo: &Path) -> Result<(), String> {
    let vectors = target_debug_bin(repo, "xdremux-metadata-vectors");
    let fixture_bin = target_debug_bin(repo, "xdremux-metadata-fixture");
    let env_map = BTreeMap::new();
    let out = run_checked(
        vectors.to_string_lossy().as_ref(),
        &[],
        repo,
        &env_map,
        Some(Duration::from_secs(60)),
    )?
    .stdout;
    let routing = out.lines().filter(|l| l.starts_with("routing\t")).count();
    let metadata = out.lines().filter(|l| l.starts_with("metadata\t")).count();
    let comment = out.lines().filter(|l| l.starts_with("comment\t")).count();
    let patch = out.lines().filter(|l| l.starts_with("patch\t")).count();
    let extent = out.lines().filter(|l| l.starts_with("extent\t")).count();
    if (routing, metadata, comment, patch, extent) != (14, 10, 7, 1, 4) {
        return Err(format!(
            "metadata vector coverage changed: routing={routing} metadata={metadata} comment={comment} patch={patch} extent={extent}"
        ));
    }
    for rel in [
        "fixtures/motion-photo/samsung/heif-ultrahdr-01.heic",
        "fixtures/motion-photo/samsung/heif-ultrahdr-02.heic",
    ] {
        let f_out = run_checked(
            fixture_bin.to_string_lossy().as_ref(),
            &[rel],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout;
        let rows = f_out.lines().filter(|l| l.starts_with("fixture\t")).count();
        if rows != 7 {
            return Err(format!("metadata fixture produced {rows} rows for {rel}"));
        }
    }
    println!("PASS Rust metadata conformance (36 vectors + 2 fixtures)");
    Ok(())
}

fn check_motion_photo_conformance(repo: &Path, work: &Path) -> Result<(), String> {
    let mp = target_debug_example(repo, "motion_photo_conformance");
    let payload_bin = target_debug_example(repo, "payload_conformance");
    let env_map = BTreeMap::new();
    let mp_s = mp.to_string_lossy().into_owned();
    let source = repo.join("fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg");
    let oppo_source = repo.join("fixtures/motion-photo/oppo/coloros15-ultrahdr-01.jpg");

    let sources = json::parse(
        &run_checked(
            &mp_s,
            &["sources"],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout,
    )?;
    let expected_sources = [
        "androidXMP",
        "legacyMicroVideoXMP",
        "oppoCoverFrame",
        "timelineFallback",
    ];
    let actual_sources: Vec<&str> = sources
        .get("presentationSources")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    if actual_sources != expected_sources {
        return Err(format!(
            "unexpected presentationSources: {actual_sources:?}"
        ));
    }

    let android = json::parse(
        &run_checked(
            &mp_s,
            &["android", source.to_string_lossy().as_ref()],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout,
    )?;
    let upper = android
        .get("video")
        .and_then(|v| v.get("upper"))
        .and_then(JsonValue::as_i64)
        .unwrap_or(0);
    let lower = android
        .get("video")
        .and_then(|v| v.get("lower"))
        .and_then(JsonValue::as_i64)
        .unwrap_or(0);
    if android.get("status").and_then(JsonValue::as_str) != Some("asset")
        || android.get("sourceKind").and_then(JsonValue::as_str) != Some("androidMotionPhotoV1")
        || android
            .get("presentationSource")
            .and_then(JsonValue::as_str)
            != Some("androidXMP")
        || upper <= lower
    {
        return Err(format!(
            "android motion photo conformance failed: {}",
            android.to_compact_string()
        ));
    }

    let oppo = json::parse(
        &run_checked(
            &mp_s,
            &["oppo", oppo_source.to_string_lossy().as_ref()],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout,
    )?;
    let matrices = oppo
        .get("vendorMetadata")
        .and_then(|v| v.get("matrixCount"))
        .and_then(JsonValue::as_i64)
        .unwrap_or(0);
    if oppo.get("status").and_then(JsonValue::as_str) != Some("asset")
        || oppo.get("sourceKind").and_then(JsonValue::as_str) != Some("oppoLivePhoto")
        || matrices <= 0
    {
        return Err(format!(
            "oppo motion photo conformance failed: {}",
            oppo.to_compact_string()
        ));
    }

    let lpex = json::parse(
        &run_checked(
            &mp_s,
            &["lpex", oppo_source.to_string_lossy().as_ref()],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout,
    )?;
    if lpex
        .get("matrixCount")
        .and_then(JsonValue::as_i64)
        .unwrap_or(0)
        <= 0
    {
        return Err(format!(
            "lpex conformance failed: {}",
            lpex.to_compact_string()
        ));
    }

    let payload_out = work.join("payload.bin");
    let payload_json = json::parse(
        &run_checked(
            payload_bin.to_string_lossy().as_ref(),
            &[
                source.to_string_lossy().as_ref(),
                "0",
                "128",
                payload_out.to_string_lossy().as_ref(),
                "1024",
                "32",
            ],
            repo,
            &env_map,
            Some(Duration::from_secs(60)),
        )?
        .stdout,
    )?;
    let payload_len = fs::metadata(&payload_out).map_err(|e| e.to_string())?.len();
    if payload_json.get("status").and_then(JsonValue::as_str) != Some("ok") || payload_len != 128 {
        return Err("motion photo payload conformance failed".into());
    }
    println!("PASS Rust Motion Photo parser, payload, and presentation contracts");
    Ok(())
}

pub fn run_motion_fixtures(
    jobs: usize,
    cli_override: Option<&Path>,
    dev_cli_override: Option<&Path>,
) -> Result<(), String> {
    let repo = repository_root()?;
    let cli = cli_override
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_CLI").map(PathBuf::from))
        .unwrap_or_else(|| target_debug_bin(&repo, "xdremux"));
    let dev_cli = dev_cli_override
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("XDREMUX_DEV_CLI").map(PathBuf::from))
        .unwrap_or_else(|| target_debug_bin(&repo, "xdremux-dev"));
    let env_map = BTreeMap::new();
    if !cli.is_file() || !dev_cli.is_file() {
        run_checked(
            "cargo",
            &["build", "--locked", "-p", "xdremux-cli"],
            &repo,
            &env_map,
            Some(Duration::from_secs(900)),
        )?;
    }

    let fixtures_root = repo.join("fixtures");
    let manifest_text = fs::read_to_string(fixtures_root.join("SHA256SUMS"))
        .map_err(|e| format!("cannot read fixtures/SHA256SUMS: {e}"))?;
    let mut entries = Vec::new();
    for line in manifest_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(expected) = parts.next() else {
            continue;
        };
        let Some(rel) = parts.next().map(str::trim) else {
            continue;
        };
        if rel.starts_with("motion-photo/") {
            entries.push((expected.to_owned(), rel.to_owned()));
        }
    }
    if entries.len() != 14 {
        return Err(format!(
            "expected 14 versioned Motion Photo fixtures, found {}",
            entries.len()
        ));
    }

    let work = temp_dir("xdremux-motion-fixtures")?;
    let workers = jobs.min(entries.len());
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Result<String, String>>>> =
        (0..entries.len()).map(|_| Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..workers {
            let next = &next;
            let entries = &entries;
            let results = &results;
            let repo = &repo;
            let fixtures_root = &fixtures_root;
            let work = &work;
            let cli = &cli;
            let dev_cli = &dev_cli;
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= entries.len() {
                    break;
                }
                let (expected, rel) = &entries[idx];
                let outcome = (|| -> Result<String, String> {
                    let source = fixtures_root.join(rel);
                    let actual = digest_file_hex(&source)
                        .map_err(|e| format!("missing fixture {rel}: {e}"))?;
                    if actual != *expected {
                        return Err(format!("Motion Photo fixture identity mismatch: {rel} ({actual} != {expected})"));
                    }
                    let stem = source
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("fixture");
                    let case_dir = work.join(format!("{idx:02}-{stem}"));
                    fs::create_dir_all(&case_dir).map_err(|e| e.to_string())?;
                    let still = case_dir.join(format!("{stem}.heic"));
                    let movie = case_dir.join(format!("{stem}.mov"));
                    let env_map = BTreeMap::new();
                    run_checked(
                        cli.to_string_lossy().as_ref(),
                        &["convert", source.to_string_lossy().as_ref(), "-o", still.to_string_lossy().as_ref()],
                        repo,
                        &env_map,
                        Some(Duration::from_secs(300)),
                    )?;
                    if fs::metadata(&still).map(|m| m.len()).unwrap_or(0) == 0
                        || fs::metadata(&movie).map(|m| m.len()).unwrap_or(0) == 0
                    {
                        return Err(format!("Rust CLI did not publish a complete Live Photo pair: {rel}"));
                    }
                    for member in [&still, &movie] {
                        let v = run_checked(
                            dev_cli.to_string_lossy().as_ref(),
                            &["validate", member.to_string_lossy().as_ref()],
                            repo,
                            &env_map,
                            Some(Duration::from_secs(120)),
                        )?;
                        if !v.stdout.lines().any(|l| l == "valid: live-photo") {
                            return Err(format!(
                                "Live Photo member failed validation ({rel}): {}",
                                output_tail(&v.stdout)
                            ));
                        }
                    }
                    Ok(format!("PASS Rust Motion Photo fixture: {rel}"))
                })();
                *results[idx].lock().unwrap() = Some(outcome);
            });
        }
    });

    let _ = fs::remove_dir_all(&work);
    for slot in results {
        let line = slot.into_inner().unwrap().expect("fixture completed")?;
        println!("{line}");
    }
    println!("PASS Rust Motion Photo real-fixture gate: fixtures=14 jobs={workers}");
    Ok(())
}

pub fn cli_main(subcommand: &str, args: impl IntoIterator<Item = String>) -> ExitCode {
    let mut iter = args.into_iter();
    let mut jobs = default_jobs();
    let mut cli: Option<PathBuf> = None;
    let mut dev_cli: Option<PathBuf> = None;
    let mut include_engine = false;
    let mut only_engine = false;

    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--include-engine-vectors" => include_engine = true,
            "--engine-only" => only_engine = true,
            "--jobs" | "-j" | "--cli" | "--dev-cli" => {
                let Some(val) = iter.next() else {
                    eprintln!("{subcommand}: {flag} requires a value");
                    return ExitCode::from(2);
                };
                match flag.as_str() {
                    "--jobs" | "-j" => match parse_jobs(&val) {
                        Ok(j) => jobs = j,
                        Err(e) => {
                            eprintln!("{subcommand}: {e}");
                            return ExitCode::from(2);
                        }
                    },
                    "--cli" => cli = Some(PathBuf::from(val)),
                    "--dev-cli" => dev_cli = Some(PathBuf::from(val)),
                    _ => unreachable!(),
                }
            }
            other => {
                eprintln!("{subcommand}: unknown option {other}");
                return ExitCode::from(2);
            }
        }
    }

    let result = match subcommand {
        "cli-smoke" => run_cli_smoke(cli.as_deref(), dev_cli.as_deref()),
        "conformance" => run_conformance(include_engine, only_engine),
        "motion-fixtures" => run_motion_fixtures(jobs, cli.as_deref(), dev_cli.as_deref()),
        other => Err(format!("unknown portable check '{other}'")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{subcommand} failed: {err}");
            ExitCode::FAILURE
        }
    }
}
