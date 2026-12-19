use std::fs;
use std::path::PathBuf;

use xdremux_motion_photo::{
    media_mdat_payloads, normalize_embedded_video, parse_oppo_motion_photo,
    resolve_live_photo_still_time, resolve_video_stream_layout, validate_live_photo_movie,
    write_live_photo_movie, MotionPhotoSourceKind,
};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/motion-photo/oppo/coloros16-dualstream-ultrahdr-01.jpg")
}

#[test]
fn real_coloros_motion_video_rewrap_preserves_compressed_media() {
    let path = fixture_path();
    assert!(
        path.is_file(),
        "missing versioned fixture {}",
        path.display()
    );
    let source = fs::read(&path).unwrap();
    let asset = parse_oppo_motion_photo(&source)
        .unwrap()
        .expect("fixture must remain a supported Motion Photo");
    let stream_count = asset
        .vendor_metadata
        .as_ref()
        .map_or(1, |metadata| metadata.stream_count.max(1));
    let layout = resolve_video_stream_layout(
        &source,
        asset.video_resource_range,
        asset.source_kind == MotionPhotoSourceKind::OppoLivePhoto,
        stream_count,
    )
    .unwrap();
    let start = usize::try_from(layout.primary.range.lower_bound).unwrap();
    let end = usize::try_from(layout.primary.range.upper_bound).unwrap();
    let embedded_video = &source[start..end];
    let normalized = normalize_embedded_video(embedded_video).unwrap();
    assert!(
        normalized.removed_vendor_bytes > 0,
        "ColorOS 16 fixture must keep exercising trailing vendor-byte normalization"
    );
    let video = normalized.data;
    let media_before = media_mdat_payloads(video).unwrap();
    assert!(
        !media_before.is_empty(),
        "fixture primary stream must contain media mdat"
    );

    let still_time = resolve_live_photo_still_time(video, asset.presentation_timestamp_us).unwrap();
    let output = write_live_photo_movie(
        video,
        "01234567-89AB-CDEF-0123-456789ABCDEF",
        still_time,
        asset.vendor_metadata.as_ref(),
    )
    .unwrap();

    if let Some(transform) = asset
        .vendor_metadata
        .as_ref()
        .and_then(xdremux_motion_photo::oppo_live_photo_transform)
    {
        let bytes = transform
            .into_iter()
            .flat_map(f64::to_be_bytes)
            .collect::<Vec<_>>();
        assert!(output.windows(bytes.len()).any(|window| window == bytes));
    }
    validate_live_photo_movie(&output, "01234567-89AB-CDEF-0123-456789ABCDEF", still_time).unwrap();
    assert_eq!(media_mdat_payloads(&output).unwrap(), media_before);
    // This VFR companion ends between movie ticks. Keep the exact coded
    // endpoint when preparing derived tracks, without patching the source.
    let timing = xdremux_motion_photo::live_hlg_timeline(&output).unwrap();
    assert_eq!((timing.track_id, timing.timescale), (2, 90_000));
    assert_eq!(timing.boundaries.len(), 90);
    assert_eq!(&timing.boundaries[88..], &[269985, 272990]);
    assert!(timing.boundaries.windows(2).all(|t| t[0] < t[1]));
    let mut wrong = output;
    let tag = b"colrnclx\x00\x09\x00\x12\x00\x09";
    let color = wrong.windows(tag.len()).position(|w| w == tag).unwrap();
    wrong[color + 11] = 1;
    assert!(xdremux_motion_photo::live_hlg_timeline(&wrong).is_err());
}
