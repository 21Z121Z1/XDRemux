#![forbid(unsafe_code)]
//! XDRemux consumer boundary. Portable format code belongs to LibLivePhoto.
mod apple_hdr_movie;
mod apple_style_bench;
mod apple_style_movie;
mod geometry;
mod payload;
mod publication;

pub use apple_hdr_movie::{
    add_cinematic_center_focus, live_hdr_primary, live_hlg_timeline, live_primary_video_timeline,
    replace_live_hdr_primary, replace_live_styled_primary, LiveHdrPrimary, LiveHlgTimeline,
    LivePrimaryVideoTimeline,
};
pub use apple_style_bench::{
    extract_apple_live_style_movie, is_semantic_matte_aux_tag, is_style_or_matte_aux_tag,
    splice_apple_live_style_tracks, strip_apple_live_style_tracks, ExtractedAuxTrack,
    ExtractedLiveStyleMovie, ExtractedMetadataTrack, LiveStyleTrackSplice,
};
pub use apple_style_movie::{
    add_apple_live_style_tracks, add_apple_live_style_tracks_with_options,
    auxiliary_hvc1_sample_entry, AppleLiveStyleAac, AppleLiveStyleAuxTrack, AppleLiveStyleControls,
    AppleLiveStyleFrames, AppleLiveStyleMovieOptions, PERSON_MATTE_VIDEO_TAG, SKIN_MATTE_VIDEO_TAG,
    SKY_MATTE_VIDEO_TAG, SMART_STYLE_DELTA_MAP_TAG, SMART_STYLE_INFO_KEY,
    SMART_STYLE_LINEAR_THUMBNAIL_TAG, TEXTURE_STYLE_INFO_KEY,
};
pub use liblivephoto::*;
// Temporary source compatibility for existing XDRemux callers. These vendor
// facts are not part of the stable LibLivePhoto facade.
pub use geometry::{oppo_live_photo_transform, presentation_geometry, write_live_photo_movie};
pub use liblivephoto::compat::*;
pub use payload::{
    copy_payload_range, copy_payload_range_with_options, CopyResult, MotionPhotoCopyError,
    DEFAULT_COPY_BUFFER_SIZE, DEFAULT_MAX_PAYLOAD_BYTES,
};
pub use publication::{
    companion_video_path, publish_live_photo_pair, reconcile_live_photo_pair, PairPublicationError,
    PairPublicationResult,
};

/// Existing product receipt labels, derived from the independent format facts.
pub fn product_source_kind(asset: &MotionAsset) -> &'static str {
    match (asset.dialect, asset.layout, asset.format) {
        (VendorDialect::Oplus, _, _) => "oppoLivePhoto",
        (_, _, AssetFormat::LegacyMicroVideo) => "legacyMicroVideoV1b",
        (_, PhysicalLayout::BmffVideoBox, _) => "androidHeifMotionPhotoV1",
        (VendorDialect::SamsungSef, _, AssetFormat::Unspecified) => "samsungSef",
        _ => "androidMotionPhotoV1",
    }
}
