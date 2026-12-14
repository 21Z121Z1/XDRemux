#![forbid(unsafe_code)]

mod additional_mapping;
pub mod de_ltm;
mod display_family;
mod display_methods;
mod display_target;
mod dual_layer;
pub use additional_mapping::{AdditionalMapping, DomainPolicy, RgbLut3d, MAX_LUT_EDGE};
pub use display_target::{
    calibrate_relative_linear, encode_pq_nits, relative_linear_to_pq, AbsoluteDisplayTarget,
    CalibrationReport, PQ_PEAK_NITS,
};
pub use dual_layer::{
    decode_hlg, decode_pq, decode_srgb, encode_hlg, encode_pq, reconstruct_bt2020_hdr,
    reconstruct_bt2020_hdr_in_space, sdr_linear_to_bt2020, GainMapSamples, LinearRgbPrimaries,
};
mod edr;
mod error;
mod gainmap;
mod info;
mod live_styles_scene;
mod scene_guidance;
mod scene_reconstruction;
pub use display_family::{
    DisplayFamily, DisplayFamilyPolicy, DisplayFamilyTarget, DisplaySchedule,
    DISPLAY_FAMILY_HEADROOM, DISPLAY_FAMILY_OFFSET,
};
pub use display_methods::{
    render_display_pixel, render_styles_display, DisplayMethods, DisplayTarget,
};
pub use live_styles_scene::{
    display_p3_luma_plane, linear_rec2020_luminance, reconstruct_live_scene_sequence,
    stabilize_live_matte_sequence, LiveFrameSemanticGuides, LiveSceneAnalysis,
    LiveSceneReconstruction, LiveStillSceneAnchor, LiveVideoMotionChain,
};
pub use scene_guidance::{SceneGuidanceMetrics, SceneGuidancePolicy};
pub use scene_reconstruction::{
    decode_styles_thumbnail, display_p3_luminance, linear_display_p3_to_bt2020,
    make_scene_gain_map, reconstruct_relative_scene, styles_thumbnail_to_linear, LinearPixel,
    LinearThumbnailEncoding, SceneGainMap, SceneReconstruction,
};
mod scene_linear;

pub use edr::{
    edr_scale_calculator, get_knee_point, get_knee_point_result, resolve, ExtractionMode,
    KneePointResult, ResolvedScale,
};
pub use error::{HdrError, Result};
pub use gainmap::{gain_map_parameters, reconstruct_gain_map, GainMapParams, GainMapRaster};
pub use info::make_private_gain_map_info_floats;
pub use scene_linear::{
    apply_iso_gain_sample, area_resize_linear_rgb, area_resize_linear_rgba_le,
    fitted_even_dimensions, iso21496_application_weight, iso_gain_application_for_alternate,
    reconstruct_scene_linear_hdr, GainMapCodes, IsoGainApplication, IsoGainChannel, SceneLinearRgb,
};
