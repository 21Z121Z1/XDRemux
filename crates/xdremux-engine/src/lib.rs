#![forbid(unsafe_code)]
mod apple_live_styles;
mod style_reconstruction;
pub use style_reconstruction::{
    plan_hdr_look_mode, plan_style_display, plan_style_reconstruction, HdrLookMode,
    StyleDisplayPlan, StyleReconstructionPlan, STYLE_RECONSTRUCTION_METADATA_VERSIONS,
};

mod apple;
mod apple_auxiliary;
mod apple_photographic_styles;
mod apple_portrait;
mod apple_portrait_geometry;
mod apple_scene;
mod apple_texture;
mod apple_texture_stats;
mod capabilities;
mod cinematic_camera;
pub mod dng_styles;
mod execution;
mod portable_inference;
mod product_policy;
mod provisional_guided_filter;
mod source_profile;
mod target;
mod target_support;

use std::collections::BTreeSet;

use xdremux_format::ChromaSampling;

pub use apple_texture::{
    apple_texture_property_list, apple_texture_tuning_profile, AppleTextureTuningProfile,
    AppleTextureValue, APPLE_TEXTURE_ANALYSIS_MAX_DIMENSION,
};
pub use apple_texture_stats::{
    analytical_cheek_attenuation, analytical_under_eye_crescent, build_texture_person_plist_value,
    compute_extended_face_roi, compute_mattify_stats, compute_skin_smooth_stats,
    compute_texture_person_stats, compute_under_eye_stats, derive_clean_room_teeth_mask_l8,
    derive_under_eye_rois, detect_bimodal_16_bin_histogram, match_faces_to_person_instances,
    rasterize_normalized_hulls_l8, FaceInstanceMatch, MattifyStats, SkinSmoothStats,
    TextureFaceObservation, TextureFacePoseDegrees, TextureMaskSet, TextureNormalizedPoint,
    TextureNormalizedRect, TexturePersonStats, UnderEyeStats,
};
pub use portable_inference::{
    build_sam_prompts_from_landmarks_76, calibrate_siglip_scene_scores,
    map_mediapipe_478_to_vision_76, InferenceBackendPreference, PortableInferenceError,
    PortableModelProfile, SamFacePrompts, SamPromptRegion, SiglipSceneLogits,
    VerificationEvidenceClass,
};

pub use apple::{
    fuse_apple_portrait_hair_mask, fuse_apple_portrait_person_mask, AppleGainMapFacts,
    AppleImageAuxiliaryFacts, AppleL8Mask, AppleL8MaskError, ApplePortraitHairFusion,
    ApplePortraitPersonFusion, AppleSemanticRole, APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES,
    APPLE_PORTRAIT_SEMANTIC_ROLES,
};
pub use apple_auxiliary::{
    build_apple_portrait_disparity_payload, build_apple_portrait_effects_matte_payload,
    build_apple_semantic_matte_payload, AppleAuxiliaryDescription, AppleAuxiliaryError,
    AppleAuxiliaryKind, AppleAuxiliaryPayload, AppleMetadataNamespace, AppleMetadataTag,
    AppleMetadataValue, APPLE_DEPTH_BLUR_EFFECT_NAMESPACE, APPLE_DEPTH_DATA_NAMESPACE,
    APPLE_PORTRAIT_EFFECTS_MATTE_NAMESPACE, APPLE_PORTRAIT_LIGHTING_EFFECT_NAMESPACE,
    APPLE_SEMANTIC_SEGMENTATION_MATTE_NAMESPACE,
};
pub use apple_live_styles::{
    apple_live_apply_portable_style, apple_live_clip_styles, apple_live_eval_reverse_key1,
    apple_live_frame_style, apple_live_learn_reverse_key1_and_delta,
    apple_live_non_bypass_frame_style, apple_live_texture_metadata,
    apple_live_texture_metadata_for_frame, estimate_live_clip_exposure_and_gain,
    fit_live_constrained_global_tone_curve, AppleLiveConstrainedGtc, AppleLiveFaceAttitude,
    AppleLiveFrameStyle, AppleLiveReverseStyleFrame, AppleLiveStyleApplyParams, AppleLiveStyleCast,
    LiveClipExposurePlan, APPLE_LIVE_DELTA_LINEAR_RANGE, APPLE_LIVE_KEY1_BYTE_COUNT,
    APPLE_LIVE_KEY1_CHANNELS, APPLE_LIVE_KEY1_GRID_H, APPLE_LIVE_KEY1_GRID_W,
    APPLE_LIVE_KEY1_PLANES, APPLE_LIVE_KEY1_TERMS, APPLE_LIVE_KEY1_VALUE_COUNT,
};
pub use apple_photographic_styles::{
    apple_log_decode, apple_log_encode, apple_style_apply_global_tone_curve,
    apple_style_apply_local, apple_style_data_apply_coefficient_deltas,
    apple_style_data_from_coefficient_deltas, apple_style_data_from_parameters,
    apple_style_data_sha256, apple_style_distribution, apple_style_face_exposure_boost,
    apple_style_fit_global_polynomial, apple_style_identity_data,
    apple_style_identity_global_tone_curve, apple_style_light_map, apple_style_linear_metadata,
    apple_style_linear_thumbnail_codes, apple_style_maker_apple_dictionary,
    apple_style_monotonic_global_tone_curve, apple_style_polynomial_basis,
    apple_style_property_list, apple_style_revert_local_data, apple_style_semantic_tone_channel,
    apple_style_solve_refinement_update, apple_style_standard_key1, parse_binary_plist,
    patch_smartstyle_plist_keys, resolve_apple_style_scene_type, serialize_binary_plist,
    validate_apple_style_data, AppleKey1Style, AppleStyleDataError, AppleStyleDataFacts,
    AppleStyleDistribution, AppleStyleGlobalToneCurve, AppleStyleLightMapRequest,
    AppleStyleLinearMetadata, AppleStylePropertyListRequest, AppleStyleRevertRequest,
    AppleStyleSampledJacobian, AppleStyleScalarRow, AppleStyleSceneClass, AppleStyleSceneDecision,
    AppleStyleSceneScores, AppleStyleSemanticTone, AppleStyleStatistics, PlistValue,
    APPLE_GENERATED_KEY1_STYLE, APPLE_LOG_A, APPLE_LOG_B, APPLE_LOG_C,
    APPLE_STYLE_BLOCK_VALUE_COUNT, APPLE_STYLE_BYTE_COUNT, APPLE_STYLE_CHANNEL_COUNT,
    APPLE_STYLE_GRID_HEIGHT, APPLE_STYLE_GRID_WIDTH, APPLE_STYLE_IDENTITY_SHA256,
    APPLE_STYLE_LIGHT_MAP_BYTE_COUNT, APPLE_STYLE_LIGHT_MAP_SIDE, APPLE_STYLE_PLANE_COUNT,
    APPLE_STYLE_POLYNOMIAL_COUNT, APPLE_STYLE_REFINEMENT_EPSILON,
    APPLE_STYLE_REFINEMENT_MAX_PIXELS, APPLE_STYLE_REFINEMENT_PARAMETER_COUNT,
    APPLE_STYLE_TILE_COUNT,
};
pub use apple_portrait::{
    build_apple_portrait_rendering_parameters, AppleRendDocument, AppleRendError, AppleRendRecord,
    AppleXhlrbControlOutput, APPLE_XHLRB_DYNAMIC_RECORD_IDS,
};
pub use apple_portrait_geometry::{
    apple_portrait_lens_profile, build_apple_portrait_disparity,
    build_inferred_apple_portrait_disparity, derive_apple_portrait_camera_calibration,
    derive_inferred_portrait_camera_calibration, f16_le_bytes_to_f32, focus_disparity,
    optical_equivalent_focal_length_from_lens_model, resolve_apple_portrait_base_orientation,
    select_single_photo_focus_region, transform_apple_portrait_focus_region,
    ApplePortraitCameraCalibration, ApplePortraitCaptureFacts, ApplePortraitDisparity,
    ApplePortraitGeometryError, ApplePortraitImageGeometry, ApplePortraitLensProfile,
    ApplePortraitLensProfileId, ApplePortraitNormalizedFocusRegion, PortraitDepthSource,
    PortraitFocusSource, SinglePhotoPortraitFocus, APPLE_PORTRAIT_FUSION_2X_PROFILE,
    APPLE_PORTRAIT_MAIN_1X_PROFILE, APPLE_PORTRAIT_TELE_3X_PROFILE,
    APPLE_PORTRAIT_TETRAPRISM_5X_PROFILE,
};
pub use apple_scene::{
    apple_style_scene_scores_from_vision_observations, AppleVisionClassificationObservation,
};
pub use capabilities::{
    CapabilityInventory, GainMapTileEncoder, OperationCapability, RasterDecoder,
    RasterDecoderCapabilities,
};
pub use cinematic_camera::{
    resolve_recorded_cinematic_focal_length, CinematicCameraError, CinematicCameraEstimate,
    CinematicCameraEstimator, CinematicCameraIntrinsics, CinematicCameraSample,
    CinematicCameraSummary,
};
pub use execution::{
    execute_conversion, ArtifactBuilder, ArtifactPublisher, ArtifactValidator, ExecutionError,
    ExecutionReceipt, ExecutionResult, ExecutionStage,
};
pub use product_policy::resolve_product_gain_map_encode_profile;
pub use provisional_guided_filter::{
    content_headroom_from_linear, encode_display_p3_rgba8, linear_difference, pack_linear_rgba_f16,
    provisional_guided_filter, unpack_linear_rgb_f16, LinearDifference,
    ProvisionalGuidedFilterError, PROVISIONAL_GUIDED_EPSILON, PROVISIONAL_GUIDED_RADIUS,
    PROVISIONAL_HDR_LOCAL_WEIGHT, PROVISIONAL_SDR_LOCAL_WEIGHT,
};
pub use source_profile::{
    gain_map_channels_from_count, gain_map_source_profile_from_hevc,
    gain_map_source_profile_from_jpeg,
};
pub use target::{ConversionTarget, TargetAssetKind, TargetCapabilities};
pub use target_support::{
    explicit_jpeg_preflight, target_preflight, EvidenceLevel, SupportClaim, TargetPreflight,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputIntent {
    #[default]
    Standard,
    OppoGallery,
}

/// Explicit dual-layer alternate encoding, independent of vendor intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrExportProfile {
    #[default]
    Compatible,
    Bt2020Pq,
    Bt2020Hlg,
}

impl std::str::FromStr for HdrExportProfile {
    type Err = &'static str;
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "compatible" => Ok(Self::Compatible),
            "bt2020-pq" => Ok(Self::Bt2020Pq),
            "bt2020-hlg" => Ok(Self::Bt2020Hlg),
            _ => Err("HDR profile must be compatible, bt2020-pq or bt2020-hlg"),
        }
    }
}

/// Output container selected for a conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputContainer {
    #[default]
    Heif,
    /// Two-image JPEG with an MPF index and ISO 21496-1 APP2 carriers.
    Jpeg,
}

impl std::str::FromStr for OutputContainer {
    type Err = &'static str;
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "heif" => Ok(Self::Heif),
            "jpeg" => Ok(Self::Jpeg),
            _ => Err("output container must be heif or jpeg"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppleFeatureRequest {
    pub photographic_styles: bool,
    pub portrait: bool,
    pub cinematic: bool,
}

impl AppleFeatureRequest {
    pub const fn any(self) -> bool {
        self.photographic_styles || self.portrait || self.cinematic
    }
}

/// Container choice for Live Photos; ordinary still/video policy is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LivePhotoOutput {
    #[default]
    Pair,
    Pvt,
}

impl std::str::FromStr for LivePhotoOutput {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "pair" => Ok(Self::Pair),
            "pvt" => Ok(Self::Pvt),
            _ => Err("Live Photo output must be pair or pvt"),
        }
    }
}

/// Motion Photo export destination. This does not alter still-image HDR policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionOutputTarget {
    ApplePair,
    ApplePvt,
    /// Resolve to the matching Google container after inspecting the still bytes.
    GoogleAuto,
    GoogleJpeg,
    GoogleHeic,
}

/// Video-container handling for Google Motion Photo exports.
/// The video container and encoded samples are always preserved unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionVideoCompatibility {
    /// Copy the complete video container unchanged, regardless of its brand.
    #[default]
    Preserve,
}

impl std::str::FromStr for MotionVideoCompatibility {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "preserve" => Ok(Self::Preserve),
            _ => Err("video compatibility must be preserve"),
        }
    }
}

impl std::str::FromStr for MotionOutputTarget {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "apple-pair" => Ok(Self::ApplePair),
            "apple-pvt" => Ok(Self::ApplePvt),
            "google-jpeg" => Ok(Self::GoogleJpeg),
            "google-heic" => Ok(Self::GoogleHeic),
            _ => {
                Err("Motion Photo target must be apple-pair, apple-pvt, google-jpeg or google-heic")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConversionRequest {
    pub output: OutputIntent,
    pub hdr_profile: HdrExportProfile,
    pub container: OutputContainer,
    /// Write the registered APP8 declaration into a two-image JPEG. The second
    /// offset's coordinate rule is not yet confirmed by an independent
    /// producer sample, so this stays opt-in.
    pub registered_jpeg_metadata: bool,
    pub apple_features: AppleFeatureRequest,
    pub live_photo_output: LivePhotoOutput,
}

impl ConversionRequest {
    /// Product intent for output that remains recognizable by OPPO Gallery.
    ///
    /// Source layout, routing bits, camera-tail handling and codec policy are
    /// implementation details resolved by the engine/runtime from this intent.
    pub const fn oppo_gallery_compatible() -> Self {
        Self {
            output: OutputIntent::OppoGallery,
            hdr_profile: HdrExportProfile::Compatible,
            container: OutputContainer::Heif,
            registered_jpeg_metadata: false,
            live_photo_output: LivePhotoOutput::Pair,
            apple_features: AppleFeatureRequest {
                photographic_styles: false,
                portrait: false,
                cinematic: false,
            },
        }
    }

    pub const fn requests_oppo_gallery_compatibility(self) -> bool {
        matches!(self.output, OutputIntent::OppoGallery)
    }

    pub fn validate_hdr_profile_intents(self) -> Result<()> {
        if self.hdr_profile != HdrExportProfile::Compatible
            && (self.requests_oppo_gallery_compatibility() || self.apple_features.any())
        {
            return Err(PlannerError::IncompatibleProductIntents(
                "explicit HDR profiles cannot be combined with OPPO Gallery compatibility or Apple editing features",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainMapChannels {
    Mono,
    Rgb,
}

impl GainMapChannels {
    pub const fn semantic_channel_count(self) -> u8 {
        match self {
            Self::Mono => 1,
            Self::Rgb => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GainMapCodec {
    Jpeg,
    Hevc,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GainMapStorageProfile {
    pub codec: GainMapCodec,
    pub chroma: Option<ChromaSampling>,
    pub luma_bit_depth: u8,
    pub chroma_bit_depth: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GainMapSourceProfile {
    pub width: u32,
    pub height: u32,
    pub channels: GainMapChannels,
    pub storage: GainMapStorageProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GainMapCodecLayout {
    pub chroma: ChromaSampling,
    pub luma_bit_depth: u8,
    pub chroma_bit_depth: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GainMapEncodeProfile {
    pub width: u32,
    pub height: u32,
    pub channels: GainMapChannels,
    pub layout: GainMapCodecLayout,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GainMapEncoderCapabilities {
    layouts: BTreeSet<GainMapCodecLayout>,
}

impl GainMapEncoderCapabilities {
    pub fn new(layouts: impl IntoIterator<Item = GainMapCodecLayout>) -> Self {
        Self {
            layouts: layouts.into_iter().collect(),
        }
    }

    pub fn supports(&self, layout: GainMapCodecLayout) -> bool {
        self.layouts.contains(&layout)
    }

    pub fn iter(&self) -> impl Iterator<Item = GainMapCodecLayout> + '_ {
        self.layouts.iter().copied()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionAnalysis {
    pub gain_map: GainMapSourceProfile,
    /// HDR metadata the source declares for the image that will be
    /// reconstructed. Absent fields stay absent.
    pub hdr_metadata: SourceHdrMetadataFacts,
}

/// Checked HDR metadata facts read from the source container.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceHdrMetadataFacts {
    pub static_metadata: xdremux_metadata::HdrStaticMetadata,
    pub registered_metadata: Option<xdremux_metadata::RegisteredHdrMetadata>,
}

impl SourceHdrMetadataFacts {
    pub fn is_empty(&self) -> bool {
        self.static_metadata.is_empty() && self.registered_metadata.is_none()
    }
}

/// Which image the planned HDR metadata describes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HdrMetadataOrigin {
    /// The source declared no HDR metadata for the reconstructed image.
    #[default]
    Absent,
    /// The source declared the metadata for the image this conversion
    /// reconstructs. Values are copied, not regenerated.
    Source,
}

/// HDR metadata carriers the output must declare for its derived HDR image.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HdrMetadataPlan {
    pub static_metadata: xdremux_metadata::HdrStaticMetadata,
    pub registered_metadata: Option<xdremux_metadata::RegisteredHdrMetadata>,
    pub origin: HdrMetadataOrigin,
}

impl HdrMetadataPlan {
    pub fn is_empty(&self) -> bool {
        self.static_metadata.is_empty() && self.registered_metadata.is_none()
    }

    pub fn carries_dynamic_metadata(&self) -> bool {
        self.registered_metadata
            .as_ref()
            .is_some_and(|m| m.dynamic_metadata.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionPlan {
    pub output: OutputIntent,
    pub hdr_profile: HdrExportProfile,
    pub container: OutputContainer,
    pub registered_jpeg_metadata: bool,
    pub gain_map_target: GainMapEncodeProfile,
    pub hdr_metadata: HdrMetadataPlan,
    pub required_capabilities: Vec<OperationCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannerError {
    InvalidGainMapProfile(&'static str),
    UnsupportedGainMapLayout(GainMapCodecLayout),
    IncompatibleProductIntents(&'static str),
    MissingOperationCapabilities(Vec<OperationCapability>),
}

impl std::fmt::Display for PlannerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidGainMapProfile(message) => {
                write!(f, "invalid Gain Map profile: {message}")
            }
            Self::UnsupportedGainMapLayout(layout) => {
                write!(
                    f,
                    "no encoder capability preserves Gain Map layout {layout:?}"
                )
            }
            Self::IncompatibleProductIntents(message) => {
                write!(f, "incompatible product intents: {message}")
            }
            Self::MissingOperationCapabilities(capabilities) => {
                f.write_str("missing required operation capabilities: ")?;
                for (index, capability) in capabilities.iter().enumerate() {
                    if index != 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{capability:?}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PlannerError {}

pub type Result<T> = std::result::Result<T, PlannerError>;

fn validate_source_profile(source: GainMapSourceProfile) -> Result<()> {
    if source.width == 0 || source.height == 0 {
        return Err(PlannerError::InvalidGainMapProfile(
            "dimensions must be non-zero",
        ));
    }
    if source.storage.luma_bit_depth == 0 || source.storage.chroma_bit_depth == 0 {
        return Err(PlannerError::InvalidGainMapProfile(
            "bit depth must be non-zero",
        ));
    }
    match (source.channels, source.storage.chroma) {
        (GainMapChannels::Mono, Some(ChromaSampling::Mono400)) => {}
        (GainMapChannels::Mono, Some(_)) => {
            return Err(PlannerError::InvalidGainMapProfile(
                "mono semantics cannot use a color chroma layout",
            ));
        }
        (GainMapChannels::Rgb, Some(ChromaSampling::Mono400)) => {
            return Err(PlannerError::InvalidGainMapProfile(
                "RGB semantics cannot use monochrome storage",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn requested_layout(source: GainMapSourceProfile) -> GainMapCodecLayout {
    let chroma = match (source.channels, source.storage.chroma) {
        (GainMapChannels::Mono, _) => ChromaSampling::Mono400,
        (GainMapChannels::Rgb, Some(chroma)) => chroma,
        (GainMapChannels::Rgb, None) => ChromaSampling::Yuv444,
    };
    GainMapCodecLayout {
        chroma,
        luma_bit_depth: source.storage.luma_bit_depth,
        chroma_bit_depth: source.storage.chroma_bit_depth,
    }
}

pub fn resolve_gain_map_encode_profile(
    source: GainMapSourceProfile,
    encoder: &GainMapEncoderCapabilities,
) -> Result<GainMapEncodeProfile> {
    validate_source_profile(source)?;
    let requested = requested_layout(source);
    let selected = if encoder.supports(requested) {
        requested
    } else if requested.chroma == ChromaSampling::Yuv422 {
        let promoted = GainMapCodecLayout {
            chroma: ChromaSampling::Yuv444,
            ..requested
        };
        if encoder.supports(promoted) {
            promoted
        } else {
            return Err(PlannerError::UnsupportedGainMapLayout(requested));
        }
    } else {
        return Err(PlannerError::UnsupportedGainMapLayout(requested));
    };

    Ok(GainMapEncodeProfile {
        width: source.width,
        height: source.height,
        channels: source.channels,
        layout: selected,
    })
}

pub fn plan_conversion(
    analysis: &ConversionAnalysis,
    request: ConversionRequest,
    capabilities: &CapabilityInventory,
) -> Result<ConversionPlan> {
    request.validate_hdr_profile_intents()?;
    if request.requests_oppo_gallery_compatibility() && request.apple_features.any() {
        return Err(PlannerError::IncompatibleProductIntents(
            "Apple features cannot be combined with OPPO Gallery compatibility",
        ));
    }

    if request.apple_features.cinematic {
        return Err(PlannerError::IncompatibleProductIntents(
            "Cinematic metadata requires a video conversion path",
        ));
    }

    if request.registered_jpeg_metadata && request.container != OutputContainer::Jpeg {
        return Err(PlannerError::IncompatibleProductIntents(
            "registered APP8 metadata applies to the two-image JPEG container",
        ));
    }
    if request.container == OutputContainer::Jpeg {
        if request.hdr_profile != HdrExportProfile::Compatible {
            return Err(PlannerError::IncompatibleProductIntents(
                "JPEG output describes the alternate image from the base colorimetry; explicit BT.2020 profiles apply to HEIF output",
            ));
        }
        if request.requests_oppo_gallery_compatibility() {
            return Err(PlannerError::IncompatibleProductIntents(
                "JPEG output cannot carry the OPPO camera tail",
            ));
        }
        if request.apple_features.any() {
            return Err(PlannerError::IncompatibleProductIntents(
                "JPEG output cannot carry Apple editing resources",
            ));
        }
    }

    let preserve_hevc = analysis.gain_map.storage.codec == GainMapCodec::Hevc
        && request.container == OutputContainer::Heif
        && request.output == OutputIntent::Standard
        && !request.apple_features.any();
    let gain_map_target = if request.container == OutputContainer::Jpeg {
        validate_source_profile(analysis.gain_map)?;
        GainMapEncodeProfile {
            width: analysis.gain_map.width,
            height: analysis.gain_map.height,
            channels: analysis.gain_map.channels,
            layout: GainMapCodecLayout {
                chroma: if analysis.gain_map.channels == GainMapChannels::Mono {
                    ChromaSampling::Mono400
                } else {
                    ChromaSampling::Yuv444
                },
                luma_bit_depth: 8,
                chroma_bit_depth: 8,
            },
        }
    } else if preserve_hevc {
        validate_source_profile(analysis.gain_map)?;
        GainMapEncodeProfile {
            width: analysis.gain_map.width,
            height: analysis.gain_map.height,
            channels: analysis.gain_map.channels,
            layout: requested_layout(analysis.gain_map),
        }
    } else {
        resolve_product_gain_map_encode_profile(
            analysis.gain_map,
            request.output,
            &capabilities.gain_map_encoder_capabilities(),
        )?
    };

    let mut required_capabilities = vec![OperationCapability::RasterDecoder(
        analysis.gain_map.storage.codec,
    )];
    if request.container == OutputContainer::Jpeg {
        if analysis.gain_map.storage.codec != GainMapCodec::Hevc {
            required_capabilities.push(OperationCapability::RasterDecoder(GainMapCodec::Hevc));
        }
    } else if !preserve_hevc {
        required_capabilities.push(OperationCapability::GainMapTileEncoder(
            gain_map_target.layout,
        ));
    }
    if request.apple_features.photographic_styles {
        required_capabilities.push(OperationCapability::PhotographicStylesAdapter);
    }
    if request.apple_features.portrait {
        required_capabilities.push(OperationCapability::PortraitAdapter);
    }

    let missing = capabilities.missing(required_capabilities.iter().copied());
    if !missing.is_empty() {
        return Err(PlannerError::MissingOperationCapabilities(missing));
    }

    // The conversion reconstructs the same alternate image: the compressed base
    // is preserved and the Gain Map keeps its declared parameters. Source
    // metadata therefore keeps describing the output. Values are copied, never
    // regenerated, and absence stays absence.
    let hdr_metadata = HdrMetadataPlan {
        static_metadata: analysis.hdr_metadata.static_metadata.clone(),
        registered_metadata: analysis.hdr_metadata.registered_metadata.clone(),
        origin: if analysis.hdr_metadata.is_empty() {
            HdrMetadataOrigin::Absent
        } else {
            HdrMetadataOrigin::Source
        },
    };

    Ok(ConversionPlan {
        output: request.output,
        hdr_profile: request.hdr_profile,
        container: request.container,
        registered_jpeg_metadata: request.registered_jpeg_metadata,
        gain_map_target,
        hdr_metadata,
        required_capabilities,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_hevc_gain_maps_do_not_need_an_encoder_or_lose_precision() {
        for depth in [8, 10, 12] {
            let analysis = ConversionAnalysis {
                gain_map: GainMapSourceProfile {
                    width: 960,
                    height: 720,
                    channels: GainMapChannels::Rgb,
                    storage: GainMapStorageProfile {
                        codec: GainMapCodec::Hevc,
                        chroma: Some(ChromaSampling::Yuv420),
                        luma_bit_depth: depth,
                        chroma_bit_depth: depth,
                    },
                },
                hdr_metadata: SourceHdrMetadataFacts::default(),
            };
            let plan = plan_conversion(
                &analysis,
                ConversionRequest::default(),
                &CapabilityInventory::new([OperationCapability::RasterDecoder(GainMapCodec::Hevc)]),
            )
            .expect("remuxing an existing HEVC resource does not require encoding");
            assert_eq!(plan.gain_map_target.layout.chroma, ChromaSampling::Yuv420);
            assert_eq!(plan.gain_map_target.layout.luma_bit_depth, depth);
            assert!(!plan
                .required_capabilities
                .iter()
                .any(|operation| matches!(operation, OperationCapability::GainMapTileEncoder(_))));
            let jpeg = plan_conversion(
                &analysis,
                ConversionRequest {
                    container: OutputContainer::Jpeg,
                    ..ConversionRequest::default()
                },
                &CapabilityInventory::new([OperationCapability::RasterDecoder(GainMapCodec::Hevc)]),
            )
            .unwrap();
            assert_eq!(jpeg.gain_map_target.layout.luma_bit_depth, 8);
            assert_eq!(
                jpeg.required_capabilities,
                vec![OperationCapability::RasterDecoder(GainMapCodec::Hevc)]
            );
        }
    }

    fn layout(chroma: ChromaSampling, bit_depth: u8) -> GainMapCodecLayout {
        GainMapCodecLayout {
            chroma,
            luma_bit_depth: bit_depth,
            chroma_bit_depth: bit_depth,
        }
    }

    fn source(
        channels: GainMapChannels,
        chroma: Option<ChromaSampling>,
        bit_depth: u8,
    ) -> GainMapSourceProfile {
        GainMapSourceProfile {
            width: 1024,
            height: 768,
            channels,
            storage: GainMapStorageProfile {
                codec: GainMapCodec::Jpeg,
                chroma,
                luma_bit_depth: bit_depth,
                chroma_bit_depth: bit_depth,
            },
        }
    }

    fn capability_inventory(
        layouts: impl IntoIterator<Item = GainMapCodecLayout>,
    ) -> CapabilityInventory {
        let mut operations = vec![OperationCapability::RasterDecoder(GainMapCodec::Jpeg)];
        operations.extend(
            layouts
                .into_iter()
                .map(OperationCapability::GainMapTileEncoder),
        );
        CapabilityInventory::new(operations)
    }

    #[test]
    fn request_exposes_product_intent_only() {
        assert_eq!(ConversionRequest::default().output, OutputIntent::Standard);
        assert!(!ConversionRequest::default().requests_oppo_gallery_compatibility());

        let request = ConversionRequest::oppo_gallery_compatible();
        assert_eq!(request.output, OutputIntent::OppoGallery);
        assert!(request.requests_oppo_gallery_compatibility());
        assert_eq!(request.apple_features, AppleFeatureRequest::default());
        assert!(!request.apple_features.any());
    }

    #[test]
    fn adaptive_policy_preserves_known_mono_420_and_444_layouts() {
        let capabilities = GainMapEncoderCapabilities::new([
            layout(ChromaSampling::Mono400, 8),
            layout(ChromaSampling::Yuv420, 8),
            layout(ChromaSampling::Yuv444, 8),
        ]);
        for (channels, chroma) in [
            (GainMapChannels::Mono, ChromaSampling::Mono400),
            (GainMapChannels::Rgb, ChromaSampling::Yuv420),
            (GainMapChannels::Rgb, ChromaSampling::Yuv444),
        ] {
            let profile =
                resolve_gain_map_encode_profile(source(channels, Some(chroma), 8), &capabilities)
                    .unwrap();
            assert_eq!(profile.layout.chroma, chroma);
            assert_eq!(profile.channels, channels);
        }
    }

    #[test]
    fn rgb_422_may_promote_losslessly_to_444_when_backend_lacks_422() {
        let capabilities = GainMapEncoderCapabilities::new([layout(ChromaSampling::Yuv444, 8)]);
        let profile = resolve_gain_map_encode_profile(
            source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv422), 8),
            &capabilities,
        )
        .unwrap();
        assert_eq!(profile.layout, layout(ChromaSampling::Yuv444, 8));
    }

    #[test]
    fn unknown_rgb_sampling_uses_444_as_information_safe_target() {
        let capabilities = GainMapEncoderCapabilities::new([layout(ChromaSampling::Yuv444, 8)]);
        let profile =
            resolve_gain_map_encode_profile(source(GainMapChannels::Rgb, None, 8), &capabilities)
                .unwrap();
        assert_eq!(profile.layout.chroma, ChromaSampling::Yuv444);
    }

    #[test]
    fn planner_never_silently_downconverts_bit_depth_or_444_chroma() {
        let eight_bit_444 = GainMapEncoderCapabilities::new([layout(ChromaSampling::Yuv444, 8)]);
        assert_eq!(
            resolve_gain_map_encode_profile(
                source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv444), 10),
                &eight_bit_444,
            ),
            Err(PlannerError::UnsupportedGainMapLayout(layout(
                ChromaSampling::Yuv444,
                10,
            )))
        );

        let only_420 = GainMapEncoderCapabilities::new([layout(ChromaSampling::Yuv420, 8)]);
        assert!(resolve_gain_map_encode_profile(
            source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv444), 8),
            &only_420,
        )
        .is_err());
    }

    #[test]
    fn planner_rejects_apple_features_with_oppo_gallery_compatibility() {
        let target = layout(ChromaSampling::Yuv420, 8);
        let capabilities = CapabilityInventory::new([
            OperationCapability::RasterDecoder(GainMapCodec::Jpeg),
            OperationCapability::GainMapTileEncoder(target),
            OperationCapability::PhotographicStylesAdapter,
            OperationCapability::PortraitAdapter,
        ]);
        let analysis = ConversionAnalysis {
            gain_map: source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv420), 8),
            hdr_metadata: SourceHdrMetadataFacts::default(),
        };

        for apple_features in [
            AppleFeatureRequest {
                photographic_styles: true,
                portrait: false,
                cinematic: false,
            },
            AppleFeatureRequest {
                photographic_styles: false,
                portrait: true,
                cinematic: false,
            },
            AppleFeatureRequest {
                photographic_styles: true,
                portrait: true,
                cinematic: false,
            },
        ] {
            let request = ConversionRequest {
                output: OutputIntent::OppoGallery,
                apple_features,
                ..ConversionRequest::default()
            };
            assert_eq!(
                plan_conversion(&analysis, request, &capabilities),
                Err(PlannerError::IncompatibleProductIntents(
                    "Apple features cannot be combined with OPPO Gallery compatibility",
                ))
            );
        }
    }

    #[test]
    fn hdr_profiles_reject_incompatible_product_intents_before_execution() {
        for profile in [HdrExportProfile::Bt2020Pq, HdrExportProfile::Bt2020Hlg] {
            for request in [
                ConversionRequest::oppo_gallery_compatible(),
                ConversionRequest {
                    apple_features: AppleFeatureRequest {
                        photographic_styles: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ConversionRequest {
                    apple_features: AppleFeatureRequest {
                        portrait: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ConversionRequest {
                    apple_features: AppleFeatureRequest {
                        cinematic: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ] {
                assert!(ConversionRequest {
                    hdr_profile: profile,
                    ..request
                }
                .validate_hdr_profile_intents()
                .is_err());
            }
            assert!(ConversionRequest {
                hdr_profile: profile,
                ..Default::default()
            }
            .validate_hdr_profile_intents()
            .is_ok());
        }
    }

    #[test]
    fn planner_requires_decoder_for_the_probed_source_codec() {
        let target = layout(ChromaSampling::Yuv444, 8);
        let capabilities =
            CapabilityInventory::new([OperationCapability::GainMapTileEncoder(target)]);
        let analysis = ConversionAnalysis {
            gain_map: source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv420), 8),
            hdr_metadata: SourceHdrMetadataFacts::default(),
        };

        assert_eq!(
            plan_conversion(&analysis, ConversionRequest::default(), &capabilities),
            Err(PlannerError::MissingOperationCapabilities(vec![
                OperationCapability::RasterDecoder(GainMapCodec::Jpeg),
            ]))
        );
    }

    #[test]
    fn cinematic_intent_is_not_silently_ignored_by_the_still_planner() {
        let request = ConversionRequest {
            apple_features: AppleFeatureRequest {
                cinematic: true,
                ..AppleFeatureRequest::default()
            },
            ..ConversionRequest::default()
        };
        assert!(request.apple_features.any());
        let analysis = ConversionAnalysis {
            gain_map: source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv420), 8),
            hdr_metadata: SourceHdrMetadataFacts::default(),
        };
        let capabilities = capability_inventory([layout(ChromaSampling::Yuv444, 8)]);
        assert_eq!(
            plan_conversion(&analysis, request, &capabilities),
            Err(PlannerError::IncompatibleProductIntents(
                "Cinematic metadata requires a video conversion path"
            ))
        );
    }

    #[test]
    fn planner_rejects_requested_apple_feature_without_its_adapter() {
        let target = layout(ChromaSampling::Yuv444, 8);
        let capabilities = capability_inventory([target]);
        let analysis = ConversionAnalysis {
            gain_map: source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv420), 8),
            hdr_metadata: SourceHdrMetadataFacts::default(),
        };
        let request = ConversionRequest {
            apple_features: AppleFeatureRequest {
                photographic_styles: true,
                portrait: false,
                cinematic: false,
            },
            ..ConversionRequest::default()
        };

        assert_eq!(
            plan_conversion(&analysis, request, &capabilities),
            Err(PlannerError::MissingOperationCapabilities(vec![
                OperationCapability::PhotographicStylesAdapter,
            ]))
        );
    }

    #[test]
    fn plan_contains_only_execution_relevant_decisions() {
        let analysis = ConversionAnalysis {
            gain_map: source(GainMapChannels::Rgb, Some(ChromaSampling::Yuv420), 8),
            hdr_metadata: SourceHdrMetadataFacts::default(),
        };
        let request = ConversionRequest {
            apple_features: AppleFeatureRequest {
                photographic_styles: true,
                portrait: false,
                cinematic: false,
            },
            ..ConversionRequest::default()
        };
        let target = layout(ChromaSampling::Yuv444, 8);
        let capabilities = CapabilityInventory::new([
            OperationCapability::RasterDecoder(GainMapCodec::Jpeg),
            OperationCapability::GainMapTileEncoder(target),
            OperationCapability::PhotographicStylesAdapter,
        ]);
        let plan = plan_conversion(&analysis, request, &capabilities).unwrap();

        assert_eq!(plan.output, OutputIntent::Standard);
        assert_eq!(plan.gain_map_target.layout, target);
        assert_eq!(
            plan.required_capabilities,
            vec![
                OperationCapability::RasterDecoder(GainMapCodec::Jpeg),
                OperationCapability::GainMapTileEncoder(target),
                OperationCapability::PhotographicStylesAdapter,
            ]
        );
    }
}
