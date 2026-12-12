#![forbid(unsafe_code)]

mod apple_portrait;
mod error;
mod exif_probe;
mod hdr;
mod icc;
mod registered_hdr;
mod registered_mapping;
pub use hdr::{ContentLightLevel, HdrStaticMetadata, HdrTransfer, MasteringDisplay};
pub use registered_hdr::{
    registered_jpeg_base_payload_len, DynamicHdrBaseParameters, DynamicHdrMetadata,
    DynamicHdrSpline, DynamicHdrStatistics, DynamicHdrToneMapping, RegisteredHdrMetadata,
    RegisteredJpegBaseDeclaration,
};
pub use registered_mapping::{RegisteredFloatLut, RegisteredMapping, RegisteredMappingExtension};
mod scene_gain_map;
pub use scene_gain_map::{
    make_scene_gain_map_metadata, make_scene_gain_map_metadata_with_capacity,
};
pub mod iso21496;
pub mod oppo;
mod oppo_heif;
pub mod ultrahdr_jpeg;

pub use apple_portrait::make_apple_portrait_focus_xmp;
pub use error::{MetadataError, Result};
pub use exif_probe::{probe_exif_camera_facts, ExifCameraFacts, ExifSubjectArea};
pub use icc::{
    identify_sdr_color_space, iso_alternate_colour_primaries, sdr_icc_rgb8_to_srgb8,
    sdr_nclx_rgb8_to_srgb8, validate_iso_alternate_icc, SdrColorSpace,
};
pub use iso21496::{
    make_apple_tmap_payload, make_apple_tmap_payload_with_channel_count,
    make_apple_tmap_payload_with_colour_space, make_hdrgm_xmp, make_imageio_native_tmap_payload,
    make_strict_tmap_payload,
};
pub use oppo::{
    adjusted_extent_for_oppo_user_comment_patch, adjusted_oppo_user_comment,
    adjusted_oppo_user_comment_in_heif, apply_oppo_user_comment_patch, find_oppo_tag_flag,
    target_oppo_tag_flags, OppoCompatibility, OppoTagFlag, OppoUserCommentPatch,
    ISO_ULTRA_HDR_FLAG, LOCAL_HDR_FLAG, OPPO_ULTRA_HDR_FLAG,
};
pub use oppo_heif::{oppo_tag_flags_in_heif, patch_oppo_user_comment_in_heif};
pub use ultrahdr_jpeg::{
    iso_gain_map_base_app2_payload, parse_heif_tmap_metadata, parse_ultrahdr_gain_map_metadata,
    UltraHdrGainMapMetadata,
};
