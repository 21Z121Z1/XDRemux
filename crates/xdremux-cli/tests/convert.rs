use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xdremux_format::ChromaSampling;
use xdremux_heif::validate_gain_map_structure;

fn public_proxdr_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/proxdr/oppo/find-x6-pro/lhdr-v1-01.heic")
}

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time must be after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xdremux-cli-convert-{}-{stamp}",
        std::process::id()
    ))
}

fn path_arg(path: &Path) -> OsString {
    path.as_os_str().to_owned()
}

#[test]
fn convert_command_executes_full_rust_proxdr_pipeline() {
    let work = unique_dir();
    fs::create_dir_all(&work).expect("temporary test directory must be created");
    let input = public_proxdr_fixture();
    let output = work.join("output.heic");

    let args = vec![
        OsString::from("convert"),
        path_arg(&input),
        OsString::from("-o"),
        path_arg(&output),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = xdremux_cli::run_from(args, &mut stdout, &mut stderr);

    assert_eq!(
        code,
        0,
        "CLI conversion failed: {}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(stderr.is_empty());
    assert!(String::from_utf8(stdout)
        .expect("CLI stdout must be UTF-8")
        .contains("converted:"));

    let converted = fs::read(&output).expect("CLI must atomically publish the output file");
    let structure =
        validate_gain_map_structure(&converted).expect("CLI output Gain Map graph must validate");
    // The real Find X6 Pro LHDR fixture carries monochrome gain semantics. The CLI
    // contract is to preserve that semantic channel count rather than force the old
    // synthetic RGB444 test shape.
    assert_eq!(structure.channel_count, 1);
    assert_eq!(structure.chroma_sampling, ChromaSampling::Mono400);
    assert_eq!(structure.luma_bit_depth, 8);
    assert_eq!(structure.chroma_bit_depth, 8);
    assert!(structure.width > 0);
    assert!(structure.height > 0);
    assert!(!converted
        .windows(b"local.lhdr.gainmap".len())
        .any(|window| window == b"local.lhdr.gainmap"));

    fs::remove_dir_all(work).expect("temporary test directory must be removed");
}

#[test]
fn convert_defaults_to_safe_sibling_and_requires_explicit_in_place_to_overwrite() {
    let work = unique_dir();
    fs::create_dir_all(&work).unwrap();
    let input = work.join("photo.heic");
    let original = fs::read(public_proxdr_fixture()).unwrap();
    fs::write(&input, &original).unwrap();

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = xdremux_cli::run_from(
        [OsString::from("convert"), path_arg(&input)],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert_eq!(
        fs::read(&input).unwrap(),
        original,
        "omitting -o must preserve source"
    );
    let sibling = work.join("photo.xdremux.heic");
    assert!(sibling.is_file());

    stdout.clear();
    stderr.clear();
    let code = xdremux_cli::run_from(
        [
            OsString::from("convert"),
            path_arg(&input),
            OsString::from("--in-place"),
        ],
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(String::from_utf8(stdout).unwrap().contains("(in place)"));
    validate_gain_map_structure(&fs::read(&input).unwrap()).unwrap();
    fs::remove_dir_all(work).unwrap();
}
