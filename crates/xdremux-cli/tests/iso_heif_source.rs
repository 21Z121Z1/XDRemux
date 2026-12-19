//! The convert entry point must accept a standalone ISO dual-layer HEIF and
//! publish valid HEIF or two-image JPEG outputs without relabeling non-PQ encodings.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xdremux_engine::{ConversionRequest, HdrExportProfile};
use xdremux_runtime::PortableRuntime;

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(path)
}

fn unique_dir() -> PathBuf {
    static UNIQUE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time must be after epoch")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "xdremux-cli-iso-heif-{}-{stamp}-{}",
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).expect("temporary directory");
    directory
}

fn path_arg(path: &Path) -> OsString {
    path.as_os_str().to_owned()
}

fn convert(input: &Path, output: &Path) -> (u8, String, String) {
    let args = vec![
        OsString::from("convert"),
        path_arg(input),
        OsString::from("-o"),
        path_arg(output),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = xdremux_cli::run_from(args, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn a_published_iso_heif_remuxes_and_validates_through_dev_cli() {
    let work = unique_dir();
    let input = fixture("proxdr/oppo/find-x7-ultra/lhdr-v2-05.heic");
    let first = work.join("first.heic");
    let second = work.join("second.heic");

    let (code, stdout, stderr) = convert(&input, &first);
    assert_eq!(code, 0, "first conversion failed: {stderr}");
    assert!(stdout.contains("converted:"), "{stdout}");

    let (code, stdout, stderr) = convert(&first, &second);
    assert_eq!(
        code, 0,
        "the published file must convert through the ISO graph path: {stderr}"
    );
    assert!(stdout.contains("converted:"), "{stdout}");

    let mut val_out = Vec::new();
    let mut val_err = Vec::new();
    let code = xdremux_cli::run_dev_from(
        vec![
            OsString::from("validate"),
            path_arg(&second),
            OsString::from("--semantic"),
            OsString::from("--json"),
        ],
        &mut val_out,
        &mut val_err,
    );
    assert_eq!(
        code,
        0,
        "validation failed: {}",
        String::from_utf8_lossy(&val_err)
    );
    let document: serde_json::Value = serde_json::from_slice(&val_out).expect("valid JSON");
    assert_eq!(document["valid"], true);
    assert_eq!(document["kind"], "iso-hdr-heif");

    fs::remove_dir_all(work).ok();
}

#[test]
fn a_non_pq_iso_source_is_not_relabeled_by_default_compatible_layout() {
    let work = unique_dir();
    let source = fs::read(fixture("proxdr/oppo/find-x7-ultra/lhdr-v2-05.heic")).unwrap();
    let hlg = work.join("hlg.heic");
    let plain = work.join("plain.heic");

    PortableRuntime::new()
        .convert_proxdr_file(
            &source,
            &hlg,
            ConversionRequest {
                hdr_profile: HdrExportProfile::Bt2020Hlg,
                ..ConversionRequest::default()
            },
            |_| {},
        )
        .unwrap();

    let (code, _, stderr) = convert(&hlg, &plain);
    assert_eq!(code, 1, "the compatible layout must not relabel HLG");
    assert!(
        stderr.contains("compatible layout declares BT.2020 PQ"),
        "{stderr}"
    );
    assert!(!plain.exists(), "a failed conversion must not publish");

    fs::remove_dir_all(work).ok();
}

#[test]
fn a_published_iso_heif_converts_to_a_two_image_jpeg() {
    let work = unique_dir();
    let input = fixture("proxdr/oppo/find-x7-ultra/lhdr-v2-05.heic");
    let pq = work.join("pq.heic");
    let jpeg = work.join("output.jpg");

    let (code, _, stderr) = convert(&input, &pq);
    assert_eq!(code, 0, "PQ conversion failed: {stderr}");

    let (code, stdout, stderr) = convert(&pq, &jpeg);
    assert_eq!(
        code, 0,
        "an ISO source must convert to a two-image JPEG: {stderr}"
    );
    assert!(stdout.contains("converted:"), "{stdout}");
    let bytes = fs::read(&jpeg).expect("the CLI must publish the JPEG");
    xdremux_format::dual_jpeg::index_dual_layer_jpeg(&bytes)
        .expect("published file must be a two-image JPEG");

    fs::remove_dir_all(work).ok();
}
