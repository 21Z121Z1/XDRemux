#![forbid(unsafe_code)]

mod canonical;
mod data_information;
mod direct;
pub mod error;
mod graph;
mod hdr_metadata;
pub mod maker_apple;
mod native;
mod orientation;
mod portable_validate;
mod semantic;
mod style_reconstruction;
mod styles;
mod texture;
mod validation;

pub use direct::{
    replace_private_jpeg_gain_map_with_hevc_tiles, DirectHevcGainMap, GainMapChannels,
    GainMapEncodeProfile, GainMapTile,
};
pub use error::{HeifError, Result};
pub use hdr_metadata::{extract_hdr_metadata, HdrMetadataProvenance, SourceHdrMetadata};
// Canonical portable final-file assembly. It consumes an ordinary source HEIF
// directly, replaces an existing canonical gain-map graph when present, and
// does not depend on an externally generated intermediate graph.
pub use maker_apple::{
    parse_bplist_int_dict, patch_exif_item_maker_apple, patch_heif_exif_maker_apple,
    read_exif_item_maker_apple_state, read_heif_maker_apple_state, serialize_bplist_int_dict,
    upsert_apple_makernote_tags, MakerAppleStylesState, APPLE_IMAGE_PROCESSING_FLAGS_TAG,
    APPLE_SMART_STYLE_EDIT_STATE_TAG, STYLES_IMAGE_PROCESSING_FLAG, TEXTURE_IMAGE_PROCESSING_FLAG,
    TEXTURE_IMAGE_PROCESSING_FLAGS,
};
pub use native::{
    has_legacy_apple_gain_map, HdrGainMapProfile, HdrMetadataAssembly, IsoGainMapAssembly,
};
pub use orientation::{primary_coded_geometry, PrimaryCodedGeometry};
pub use portable_validate::{
    validate_portable_oppo_portrait_heif, validate_portable_portrait_heif,
    validate_portable_styles_and_texture_heif, PortablePortraitValidationFacts,
    PortableStylesValidationFacts,
};
pub use semantic::{
    attach_portable_focus_xmp, attach_portable_portrait_disparity, attach_portable_semantic_mattes,
    merge_apple_semantic_auxiliary_heif, transplant_apple_semantic_auxiliary_heif,
    AppleSemanticMatteRole, PortableSemanticAssembly,
};
pub use style_reconstruction::{
    extract_style_display_mattes, extract_style_reconstruction_resources, primary_image_signature,
    strip_apple_styles_still_heif, validate_deltm_linear_thumbnail, StyleDisplayMatte,
    StyleReconstructionResources,
};
pub use styles::{assemble_photographic_styles_heif, PhotographicStylesAssembly};
pub use texture::{
    assemble_portable_texture_styles_heif, assemble_texture_styles_heif,
    has_texture_style_metadata, PortableTextureStyleMask, TextureStyleMask, TEXTURE_METADATA_URI,
};
pub use validation::{
    derived_tmap_payload, extract_gain_map_hevc_resources, primary_icc_profile,
    primary_image_item_id, primary_sdr_color_space, validate_gain_map_semantics,
    validate_gain_map_structure, validate_hdr_gain_map_profile, GainMapHevcResources,
    GainMapSemantics, GainMapStructure, HdrOutputColor, HdrProfileSemantics,
};

pub fn assemble_iso_gain_map_heif(
    source: &[u8],
    assembly: &IsoGainMapAssembly<'_>,
) -> Result<Vec<u8>> {
    if assembly.profile.is_some() {
        primary_sdr_color_space(source)?;
    }
    let output = canonical::assemble_iso_gain_map_heif(source, assembly)?;
    let output = data_information::ensure_canonical_data_information_box(&output)?;
    if let Some(profile) = assembly.profile {
        validate_hdr_gain_map_profile(&output, profile.transfer)?;
    }
    Ok(output)
}
