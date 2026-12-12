use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xdremux_heif::validate_gain_map_structure;
use xdremux_motion_photo::{
    read_apple_content_identifier, read_live_photo_content_identifier, read_live_photo_still_time,
    validate_live_photo_movie,
};
use xdremux_runtime::PortableRuntime;

fn fixture(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/motion-photo")
        .join(relative)
}

fn unique_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xdremux-runtime-{label}-{}-{stamp}",
        std::process::id()
    ))
}

fn exercise(relative: &str, expect_gain_map: bool) {
    let input = fixture(relative);
    let source = fs::read(&input).expect("versioned Motion Photo fixture must be readable");
    let work = unique_dir(
        Path::new(relative)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("motion-photo"),
    );
    fs::create_dir_all(&work).expect("temporary output directory");
    let image = work.join("capture.heic");

    let receipt = PortableRuntime::new()
        .convert_motion_photo_file(&source, &input, &image)
        .unwrap_or_else(|error| panic!("{relative}: Rust runtime failed: {error}"));
    assert_eq!(
        receipt.source_had_gain_map, expect_gain_map,
        "{relative}: source gain-map classification"
    );

    let still = fs::read(&receipt.image).expect("published Live Photo still");
    let movie = fs::read(&receipt.video).expect("published Live Photo movie");
    let still_id = read_apple_content_identifier(&still)
        .expect("read still identifier")
        .expect("still identifier exists");
    let movie_id = read_live_photo_content_identifier(&movie)
        .expect("read movie identifier")
        .expect("movie identifier exists");
    assert_eq!(still_id, receipt.content_identifier);
    assert_eq!(movie_id, receipt.content_identifier);
    let still_time = read_live_photo_still_time(&movie)
        .expect("read still-time metadata")
        .expect("still-time metadata exists");
    assert!((still_time - receipt.still_time_seconds).abs() < 1.0 / 600.0);
    validate_live_photo_movie(&movie, &movie_id, receipt.still_time_seconds)
        .expect("published movie must satisfy Live Photo contract");

    let parsed_source = xdremux_motion_photo::MotionPhoto::parse(
        xdremux_motion_photo::Input::SingleFile(&source),
        xdremux_motion_photo::ParseOptions::compatible(),
    )
    .unwrap();
    assert!(xdremux_motion_photo::apple::read_presentation(&movie)
        .unwrap()
        .unwrap()
        .equivalent(receipt.presentation));
    if let Some(time) = parsed_source.presentation_time() {
        assert!(receipt.presentation.equivalent(time));
    }
    assert!(receipt
        .conversion_report
        .resources
        .iter()
        .any(|r| r.disposition == xdremux_motion_photo::Disposition::TranscodeRequired));
    assert!(receipt
        .conversion_report
        .resources
        .iter()
        .any(|r| r.disposition == xdremux_motion_photo::Disposition::Dropped));
    if expect_gain_map {
        validate_gain_map_structure(&still).unwrap_or_else(|error| {
            panic!("{relative}: final HEIF Gain Map graph invalid: {error}")
        });
    } else {
        assert!(
            validate_gain_map_structure(&still).is_err(),
            "{relative}: SDR source unexpectedly gained an ISO Gain Map graph"
        );
    }

    fs::remove_dir_all(work).expect("remove temporary output directory");
}

#[test]
fn samsung_ultrahdr_jpeg_becomes_valid_hdr_live_photo() {
    exercise("samsung/jpeg-ultrahdr-01.jpg", true);
}

#[test]
#[ignore = "real-device vendor matrix; invoked explicitly by the Rust CLI gate"]
fn real_jpeg_motion_photo_vendor_matrix() {
    for (relative, expect_gain_map) in [
        ("vivo/android-v1-sdr-01.jpg", false),
        ("vivo/android-v1-sdr-02.jpg", false),
        ("samsung/jpeg-ultrahdr-01.jpg", true),
        ("samsung/jpeg-ultrahdr-02.jpg", true),
        ("xiaomi/android-v1-ultrahdr-01.jpg", true),
        ("oppo/coloros15-ultrahdr-01.jpg", true),
        ("oppo/coloros15-ultrahdr-02.jpg", true),
        ("oppo/coloros15-ultrahdr-03.jpg", true),
        ("oppo/coloros16-dualstream-ultrahdr-01.jpg", true),
        ("oppo/coloros16-dualstream-ultrahdr-02.jpg", true),
    ] {
        exercise(relative, expect_gain_map);
    }
}

#[test]
fn live_guides_require_one_rgb_raster_at_each_source_pts() {
    use xdremux_motion_photo::{
        live_hlg_timeline, normalize_embedded_video, parse_oppo_motion_photo,
        resolve_video_stream_layout,
    };
    use xdremux_runtime::prepare_portable_live_styles;
    let bytes = fs::read(fixture("oppo/coloros16-dualstream-ultrahdr-01.jpg")).unwrap();
    let asset = parse_oppo_motion_photo(&bytes).unwrap().unwrap();
    let layout = resolve_video_stream_layout(
        &bytes,
        asset.video_resource_range,
        true,
        asset.vendor_metadata.unwrap().stream_count,
    )
    .unwrap();
    let range = layout.primary.range;
    let movie =
        normalize_embedded_video(&bytes[range.lower_bound as usize..range.upper_bound as usize])
            .unwrap()
            .data;
    let mut pts = live_hlg_timeline(movie).unwrap().boundaries;
    assert_eq!(pts.pop(), Some(272990));
    let rgb = vec![128; 89 * 2 * 2 * 6];
    let guides = prepare_portable_live_styles(movie, &pts, 2, 2, &rgb).unwrap();
    assert_eq!(guides.frames.len(), 89);
    assert!(guides.neutral_texture.starts_with(b"bplist00"));
    assert!(guides
        .frames
        .iter()
        .all(|frame| frame.apple_log_codes.len() == 12 && frame.metadata.starts_with(b"bplist00")));
    assert!(prepare_portable_live_styles(movie, &pts, 2, 2, &rgb[1..]).is_err());
    pts[45] += 1;
    assert!(prepare_portable_live_styles(movie, &pts, 2, 2, &rgb).is_err());
}
