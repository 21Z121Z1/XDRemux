#![forbid(unsafe_code)]

mod categorize;
mod hdr_look;
mod i18n;
mod models;
mod reconstruct_styles;
mod validate;

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::{error::ErrorKind, ArgGroup, Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use i18n::{message, Language};
use serde_json::json;
use xdremux_engine::{
    explicit_jpeg_preflight, target_preflight, AppleFeatureRequest, ConversionRequest,
    ConversionTarget, HdrExportProfile, InferenceBackendPreference, LivePhotoOutput,
    MotionOutputTarget, MotionVideoCompatibility, PortableModelProfile, TargetAssetKind,
    TargetPreflight,
};
use xdremux_runtime::{
    is_harmony_motion_photo, motion_photo_checkpoint_path, plan_batch_items,
    resolve_motion_output_target, AndroidMotionPhotoFileReceipt, AndroidMotionPhotoPairSource,
    ApplePortraitSemanticProfile, BatchAssetKind, BatchExecutionOptions, BatchPlanOptions,
    BatchSuccessDisposition, PortableInferConfig, PortablePortraitOptions, PortableRuntime,
    PortableStylesOptions, VendorMetadataCarry,
};
use xdremux_source::{
    inspect_path, motion_still_encoding, probe_bytes, MotionStillEncoding, SourceAsset,
    SourceInspection,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliOutcome {
    Success,
    Failure,
    Usage,
}

impl CliOutcome {
    pub(crate) const fn exit_code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failure => 1,
            Self::Usage => 2,
        }
    }

    pub(crate) const fn from_success(success: bool) -> Self {
        if success {
            Self::Success
        } else {
            Self::Failure
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "xdremux",
    version,
    about = "Convert and inspect ProXDR and Motion Photo assets with the canonical Rust runtime.",
    disable_help_subcommand = true
)]
struct Cli {
    /// Human-readable language (en or zh-CN); JSON is never translated.
    #[arg(long, global = true, value_name = "LANG", value_parser = Language::parse)]
    lang: Option<Language>,
    #[command(subcommand)]
    command: RootCommand,
}

#[derive(Debug, Subcommand)]
enum RootCommand {
    /// Render HDR stills and Live Photos with De-LTM or the original look.
    HdrLook(hdr_look::HdrLookArgs),
    /// Reconstruct relative scene HDR using a photo's embedded Photographic Styles resources (macOS).
    ReconstructStyles(reconstruct_styles::ReconstructStylesArgs),
    /// Infer B-conservative Photographic Styles and Texture Styles from a DNG and its HDR preview (macOS).
    DngStyles(DngStylesArgs),
    /// Inspect one input without converting it.
    Inspect(InspectArgs),
    /// Convert one supported source with the unified Rust engine/runtime.
    Convert(ConvertArgs),
    /// Convert a deterministic batch of supported assets.
    Batch(BatchArgs),
    /// Classify photo assets and publish them into deterministic folders.
    Categorize(categorize::CategorizeArgs),
    /// Validate one canonical output without converting it.
    Validate(validate::ValidateArgs),
    /// List or verify local portable ONNX models for cross-platform Portrait and Styles inference.
    Models(models::ModelsArgs),
}

#[derive(Debug, Args)]
struct DngStylesArgs {
    /// OPPO Find X9 Ultra DNG with a full-size Display P3 JPEG and ISO gain map.
    #[arg(long)]
    input: PathBuf,
    /// New HEIC file. Existing files are never replaced.
    #[arg(long)]
    output: PathBuf,
    /// Texture Styles backend: auto (default), portable (ONNX + clean-room CPU), or apple (macOS).
    #[arg(long, default_value = "auto", value_name = "auto|portable|apple", value_parser = parse_inference_backend)]
    inference_backend: InferenceBackendPreference,
    /// Directory containing models.json and ONNX weights for portable Texture inference.
    #[arg(long, value_name = "DIR")]
    models_dir: Option<PathBuf>,
    /// Portable ONNX model profile: standard (default) or high-quality.
    #[arg(long, default_value = "standard", value_name = "standard|high-quality", value_parser = models::parse_profile)]
    model_profile: PortableModelProfile,
    /// Explicitly allow user-supplied research-only model weights during portable inference.
    #[arg(long)]
    allow_research_models: bool,
}

impl DngStylesArgs {
    fn uses_portable_texture(&self) -> bool {
        match self.inference_backend {
            InferenceBackendPreference::Portable => true,
            InferenceBackendPreference::Apple => false,
            InferenceBackendPreference::Auto => {
                self.models_dir.is_some()
                    || self.allow_research_models
                    || self.model_profile != PortableModelProfile::Standard
            }
        }
    }
}

#[derive(Debug)]
struct CinematicEnvelopeArgs {
    /// Ordinary input video; it is never replaced.
    input: PathBuf,
    /// New MOV output path; existing files are never replaced.
    output: PathBuf,
    options: xdremux_runtime::CinematicEnvelopeOptions,
}

#[derive(Debug, Args)]
struct InspectArgs {
    /// Input ProXDR HEIC or supported Motion Photo.
    #[arg(value_name = "INPUT")]
    input: PathBuf,
    /// Emit the stable machine-readable inspection schema.
    #[arg(long)]
    json: bool,
}

fn parse_inference_backend(raw: &str) -> Result<InferenceBackendPreference, String> {
    raw.parse::<InferenceBackendPreference>()
        .map_err(|msg| format!("{msg} (got '{raw}')"))
}

fn parse_focus_point(raw: &str) -> Result<(f64, f64), String> {
    let mut parts = raw.split(',');
    let x_str = parts
        .next()
        .ok_or_else(|| "expected X,Y normalized coordinates (e.g. 0.5,0.4)".to_owned())?;
    let y_str = parts
        .next()
        .ok_or_else(|| "expected X,Y normalized coordinates (e.g. 0.5,0.4)".to_owned())?;
    if parts.next().is_some() {
        return Err("expected exactly two comma-separated coordinates X,Y".to_owned());
    }
    let x: f64 = x_str
        .trim()
        .parse()
        .map_err(|e| format!("invalid focus-point X '{x_str}': {e}"))?;
    let y: f64 = y_str
        .trim()
        .parse()
        .map_err(|e| format!("invalid focus-point Y '{y_str}': {e}"))?;
    if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err("focus-point coordinates must be finite and within [0.0, 1.0]".to_owned());
    }
    Ok((x, y))
}

fn parse_portrait_aperture(raw: &str) -> Result<f64, String> {
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|e| format!("invalid --portrait-aperture '{raw}': {e}"))?;
    if !value.is_finite() || !(1.0..=32.0).contains(&value) {
        return Err("--portrait-aperture must be finite and between 1.0 and 32.0".to_owned());
    }
    Ok(value)
}

#[derive(Debug, Args, Default)]
struct ProductConversionArgs {
    /// Explicit HDR alternate encoding for ProXDR stills; compatible retains the default layout.
    #[arg(long, default_value = "compatible", value_name = "compatible|bt2020-pq|bt2020-hlg", conflicts_with_all = ["oppo_compatible", "apple_portrait", "apple_portrait_oppo", "apple_styles", "apple_cinematic"])]
    hdr_profile: HdrExportProfile,
    /// Live Photo container: pair (default) or pvt directory; other assets keep their format.
    #[arg(long, default_value = "pair", value_name = "pair|pvt")]
    live_photo_output: LivePhotoOutput,
    /// Write the registered APP8 declaration into a two-image JPEG.
    ///
    /// The reduced-view offset is not yet confirmed by an independent producer
    /// sample, so this stays opt-in.
    #[arg(long, conflicts_with_all = ["oppo_compatible", "apple_portrait", "apple_portrait_oppo", "apple_styles", "apple_cinematic"])]
    jpeg_registered_metadata: bool,
    /// Preserve compatibility with OPPO Gallery when converting ProXDR still images.
    #[arg(long, conflicts_with_all = ["apple_portrait", "apple_portrait_oppo", "apple_styles", "apple_cinematic"])]
    oppo_compatible: bool,
    /// Generate or preserve the complete Apple Portrait editing resource set (cross-platform).
    #[arg(long, conflicts_with_all = ["oppo_compatible", "apple_portrait_oppo", "apple_styles", "apple_cinematic"])]
    apple_portrait: bool,
    /// Use OPPO depth and available masks without Vision; reduced portrait effects (macOS).
    #[arg(long, conflicts_with_all = ["oppo_compatible", "apple_portrait", "apple_styles", "apple_cinematic"])]
    apple_portrait_oppo: bool,
    /// Generate Photographic Styles and Texture Styles for HDR stills (cross-platform) and Live Photos (macOS 27).
    #[arg(long, conflicts_with_all = ["oppo_compatible", "apple_portrait", "apple_portrait_oppo", "apple_cinematic"])]
    apple_styles: bool,
    /// Infer pending Cinematic editing metadata for ordinary video (macOS 27).
    #[arg(long, conflicts_with_all = ["oppo_compatible", "apple_portrait", "apple_portrait_oppo", "apple_styles"])]
    apple_cinematic: bool,
    /// Inference backend for Portrait/Styles: auto (default), portable (ONNX), or apple (macOS).
    #[arg(long, default_value = "auto", value_name = "auto|portable|apple", value_parser = parse_inference_backend)]
    inference_backend: InferenceBackendPreference,
    /// Directory containing models.json and ONNX weights for portable inference.
    #[arg(long, value_name = "DIR")]
    models_dir: Option<PathBuf>,
    /// Portable ONNX model profile: standard (default) or high-quality.
    #[arg(long, default_value = "standard", value_name = "standard|high-quality", value_parser = models::parse_profile)]
    model_profile: PortableModelProfile,
    /// Explicitly allow user-supplied research-only model weights (such as Depth Pro 2).
    #[arg(long)]
    allow_research_models: bool,
    /// Explicit normalized focus point X,Y in [0,1] for portable Portrait conversion.
    #[arg(long, value_name = "X,Y", value_parser = parse_focus_point, requires = "apple_portrait")]
    focus_point: Option<(f64, f64)>,
    /// Simulated Portrait aperture f-number in [1.0, 32.0] for portable Portrait conversion.
    #[arg(long, value_name = "F", value_parser = parse_portrait_aperture, requires = "apple_portrait")]
    portrait_aperture: Option<f64>,
    /// Override recorded/automatically estimated Cinematic 35mm-equivalent focal length.
    #[arg(long, value_name = "MM", requires = "apple_cinematic")]
    focal_length_35mm: Option<f32>,
    /// Assumed capture aperture for Cinematic rendering metadata.
    #[arg(long, value_name = "F", requires = "apple_cinematic")]
    aperture: Option<f32>,
}

impl ProductConversionArgs {
    fn request(&self) -> ConversionRequest {
        let mut request = if self.oppo_compatible {
            ConversionRequest::oppo_gallery_compatible()
        } else if self.apple_portrait || self.apple_portrait_oppo {
            ConversionRequest {
                apple_features: AppleFeatureRequest {
                    portrait: true,
                    ..AppleFeatureRequest::default()
                },
                ..ConversionRequest::default()
            }
        } else if self.apple_cinematic {
            ConversionRequest {
                apple_features: AppleFeatureRequest {
                    cinematic: true,
                    ..AppleFeatureRequest::default()
                },
                ..ConversionRequest::default()
            }
        } else if self.apple_styles {
            ConversionRequest {
                apple_features: AppleFeatureRequest {
                    photographic_styles: true,
                    ..AppleFeatureRequest::default()
                },
                ..ConversionRequest::default()
            }
        } else {
            ConversionRequest::default()
        };
        request.live_photo_output = self.live_photo_output;
        request.hdr_profile = self.hdr_profile;
        request.registered_jpeg_metadata = self.jpeg_registered_metadata;
        request
    }

    fn cinematic_options(&self) -> xdremux_runtime::CinematicEnvelopeOptions {
        xdremux_runtime::CinematicEnvelopeOptions {
            focal_length: self.focal_length_35mm.map_or(
                xdremux_runtime::CinematicFocalLength::Automatic,
                xdremux_runtime::CinematicFocalLength::Assumed,
            ),
            aperture: self.aperture.unwrap_or(2.8),
        }
    }

    fn portrait_profile(&self) -> ApplePortraitSemanticProfile {
        if self.apple_portrait_oppo {
            ApplePortraitSemanticProfile::OppoNative
        } else {
            ApplePortraitSemanticProfile::Complete
        }
    }

    #[cfg(target_os = "macos")]
    fn has_portable_override(&self) -> bool {
        self.models_dir.is_some()
            || self.allow_research_models
            || self.focus_point.is_some()
            || self.portrait_aperture.is_some()
            || self.model_profile != PortableModelProfile::Standard
    }

    fn should_use_portable_for_proxdr(&self) -> Result<bool, String> {
        if self.apple_portrait_oppo {
            #[cfg(target_os = "macos")]
            return Ok(false);
            #[cfg(not(target_os = "macos"))]
            return Err("--apple-portrait-oppo requires macOS ImageIO/Core Image".to_owned());
        }
        match self.inference_backend {
            InferenceBackendPreference::Portable => Ok(true),
            InferenceBackendPreference::Apple => {
                #[cfg(target_os = "macos")]
                {
                    Ok(false)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Err(
                        "--inference-backend apple requires macOS; use auto or portable on this platform"
                            .to_owned(),
                    )
                }
            }
            InferenceBackendPreference::Auto => {
                #[cfg(target_os = "macos")]
                {
                    Ok(self.has_portable_override() || resolve_apple_adapter_executable().is_err())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Ok(true)
                }
            }
        }
    }
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("motion_destination").multiple(true)))]
struct ConvertArgs {
    /// Input ProXDR, Motion Photo, or ordinary video with --apple-cinematic.
    #[arg(long, value_name = "INPUT")]
    input: PathBuf,
    /// Output HEIC, MOV, or Google Motion Photo JPEG; Cinematic uses .xdremux.mov.
    #[arg(long, value_name = "OUTPUT")]
    output: Option<PathBuf>,
    /// Destination. `standard` and `google` are aliases of `android-standard`. Vendor targets publish a real file.
    #[arg(
        long,
        value_name = "TARGET",
        group = "motion_destination",
        conflicts_with_all = ["live_photo_output", "oppo_compatible"]
    )]
    target: Option<ConversionTarget>,
    /// Motion Photo destination; Google targets produce one file without transcoding.
    #[arg(
        long,
        value_name = "apple-pair|apple-pvt|google-jpeg|google-heic",
        group = "motion_destination",
        conflicts_with = "live_photo_output"
    )]
    motion_target: Option<MotionOutputTarget>,
    /// Companion Apple Live Photo MOV (requires a Google HEIC-capable destination).
    #[arg(long, value_name = "MOV", requires = "motion_destination")]
    motion_video: Option<PathBuf>,
    /// Preserve all video container bytes (the only supported mode).
    #[arg(long, value_name = "preserve", requires = "motion_destination")]
    motion_video_compat: Option<MotionVideoCompatibility>,
    /// Write a complete Google Motion Photo resource audit as JSON to stdout.
    #[arg(long, requires = "motion_destination")]
    motion_report_json: bool,
    /// Continue after the unverified-target warning. Does not enable a missing encoder.
    #[arg(long, requires = "target")]
    accept_unverified_target: bool,
    /// Use a source-bound fixed-view camera estimate; explicit --focal-length-35mm takes priority.
    #[arg(long, value_name = "JSON", requires = "apple_cinematic")]
    cinematic_camera_estimate: Option<PathBuf>,
    #[command(flatten)]
    product: ProductConversionArgs,
}

impl ConvertArgs {
    fn cinematic_options(&self) -> xdremux_runtime::CinematicEnvelopeOptions {
        let mut options = self.product.cinematic_options();
        if self.product.focal_length_35mm.is_none() {
            if let Some(path) = &self.cinematic_camera_estimate {
                options.focal_length =
                    xdremux_runtime::CinematicFocalLength::CameraEstimate(path.clone());
            }
        }
        options
    }
}

fn default_batch_jobs() -> usize {
    std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .min(4)
}

fn parse_batch_jobs(raw: &str) -> Result<usize, String> {
    let jobs = raw
        .parse::<usize>()
        .map_err(|error| format!("invalid --jobs value {raw:?}: {error}"))?;
    if jobs == 0 {
        return Err("--jobs must be greater than zero".to_owned());
    }
    Ok(jobs)
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("motion_destination").multiple(true)))]
struct BatchArgs {
    /// Explicit input file. Repeat to add multiple files.
    #[arg(long = "input", value_name = "FILE")]
    inputs: Vec<PathBuf>,
    /// Discover image inputs, or video inputs with --apple-cinematic. Repeatable.
    #[arg(long = "input-dir", value_name = "DIR")]
    input_dirs: Vec<PathBuf>,
    /// Recurse below each input directory. Symlinks are never followed.
    #[arg(long)]
    recursive: bool,
    /// Place generated HEIC or Cinematic MOV outputs in this directory.
    ///
    /// When omitted, each output is written beside its source with an .xdremux suffix.
    #[arg(long, value_name = "DIR")]
    output_dir: Option<PathBuf>,
    /// Destination for every item. `standard` and `google` are aliases of `android-standard`.
    #[arg(
        long,
        value_name = "TARGET",
        group = "motion_destination",
        conflicts_with_all = ["live_photo_output", "oppo_compatible"]
    )]
    target: Option<ConversionTarget>,
    /// Motion Photo destination: Apple pair/PVT or one Google JPEG/HEIC file.
    #[arg(
        long,
        value_name = "apple-pair|apple-pvt|google-jpeg|google-heic",
        group = "motion_destination",
        conflicts_with = "live_photo_output"
    )]
    motion_target: Option<MotionOutputTarget>,
    /// Preserve all video container bytes (the only supported mode).
    #[arg(long, value_name = "preserve", requires = "motion_destination")]
    motion_video_compat: Option<MotionVideoCompatibility>,
    /// Continue after the unverified-target warning. Does not enable a missing encoder.
    #[arg(long, requires = "target")]
    accept_unverified_target: bool,
    /// Reuse a completed Live Photo pair only when durable source provenance matches.
    #[arg(long)]
    skip_existing: bool,
    /// Resume completed Live Photo work from the durable checkpoint and retry remaining items.
    #[arg(long)]
    resume: bool,
    /// Durable Motion Photo checkpoint base path.
    ///
    /// The v4 journal is stored at this path with `.motion-photo.v4` appended.
    #[arg(long, value_name = "FILE")]
    checkpoint: Option<PathBuf>,
    /// File converted assets by asset type and primary capture mode.
    #[arg(long)]
    categorize: bool,
    #[command(flatten)]
    product: ProductConversionArgs,
    /// Maximum number of concurrent conversions; must be greater than zero.
    #[arg(
        long,
        default_value_t = default_batch_jobs(),
        value_name = "N",
        value_parser = parse_batch_jobs
    )]
    jobs: usize,
    /// Emit one machine-readable JSON receipt instead of human progress.
    #[arg(long)]
    json: bool,
}

fn write_clap_error(
    language: Language,
    error: clap::Error,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let kind = error.kind();
    let outcome = match error.exit_code() {
        0 => CliOutcome::Success,
        1 => CliOutcome::Failure,
        _ => CliOutcome::Usage,
    };
    let rendered = if language == Language::ZhCn
        && !matches!(kind, ErrorKind::DisplayHelp | ErrorKind::DisplayVersion)
    {
        // Keep clap's exact argument/value diagnostics intact. Its underlying
        // formatter is English; this CLI-owned context and help are localized.
        format!(
            "{}\n{error}",
            language.text(
                "error: invalid command-line arguments; see --help.",
                "错误：命令行参数无效。请使用 --help 查看用法。"
            )
        )
    } else {
        error.to_string()
    };
    let result = if matches!(kind, ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        write!(stdout, "{rendered}")
    } else {
        write!(stderr, "{rendered}")
    };
    if result.is_err() {
        return CliOutcome::Failure;
    }
    outcome
}

/// Describe the HDR metadata the conversion carried from the source.
///
/// Values are reported as preserved source facts. Dynamic metadata is retained
/// with syntax checks only; its display mapping is a separate capability.
fn hdr_metadata_report(
    language: Language,
    metadata: &xdremux_engine::HdrMetadataPlan,
) -> Option<String> {
    if metadata.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if metadata.static_metadata.mastering_display.is_some() {
        parts.push("mastering display");
    }
    if metadata.static_metadata.content_light_level.is_some() {
        parts.push("content light level");
    }
    if metadata.carries_dynamic_metadata() {
        parts.push("dynamic metadata (syntax-checked, display mapping not applied)");
    }
    if parts.is_empty() {
        parts.push("registered metadata");
    }
    Some(message!(
        language,
        "HDR metadata preserved from source: {}",
        "已保留源文件 HDR 元数据：{}",
        parts.join(", ")
    ))
}

fn parse_cli_language(
    args: impl IntoIterator<Item = OsString>,
    language: Language,
) -> Result<Cli, clap::Error> {
    let matches = i18n::command(Cli::command(), language)
        .try_get_matches_from(std::iter::once(OsString::from("xdremux")).chain(args))?;
    Cli::from_arg_matches(&matches)
}

#[cfg(test)]
fn parse_cli(args: impl IntoIterator<Item = OsString>) -> Result<Cli, clap::Error> {
    parse_cli_language(args, Language::En)
}

fn write_root_help(language: Language, stdout: &mut impl Write) -> CliOutcome {
    let mut command = i18n::command(Cli::command(), language);
    match command
        .write_long_help(&mut *stdout)
        .and_then(|()| writeln!(stdout))
    {
        Ok(()) => CliOutcome::Success,
        Err(_) => CliOutcome::Failure,
    }
}

fn write_human(
    language: Language,
    inspection: &SourceInspection,
    output: &mut impl Write,
) -> io::Result<()> {
    writeln!(
        output,
        "{}",
        message!(
            language,
            "input: {}",
            "输入：{}",
            inspection.input.display()
        )
    )?;
    writeln!(
        output,
        "{}",
        message!(language, "kind: {}", "类型：{}", inspection.asset.kind())
    )?;
    match &inspection.asset {
        SourceAsset::MotionPhoto {
            source_kind,
            still,
            video,
            presentation_timestamp_us,
            presentation_source,
            stream_count,
        } => {
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "source-kind: {source_kind}",
                    "源类型：{source_kind}"
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "still: offset={} length={}",
                    "静态图像：偏移={} 长度={}",
                    still.offset,
                    still.length
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "video: offset={} length={}",
                    "视频：偏移={} 长度={}",
                    video.offset,
                    video.length
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "streams: {stream_count}",
                    "流数量：{stream_count}"
                )
            )?;
            if let Some(value) = presentation_timestamp_us {
                writeln!(
                    output,
                    "{}",
                    message!(
                        language,
                        "presentation-timestamp-us: {value}",
                        "显示时间戳（微秒）：{value}"
                    )
                )?;
            }
            if let Some(value) = presentation_source {
                writeln!(
                    output,
                    "{}",
                    message!(
                        language,
                        "presentation-source: {value}",
                        "显示时间来源：{value}"
                    )
                )?;
            }
        }
        SourceAsset::ProXdr {
            hdr_mode,
            metadata_float_count,
            gain_map_bytes,
            manifest_entry_count,
            has_local_hdr_info,
        } => {
            writeln!(
                output,
                "{}",
                message!(language, "hdr-mode: {hdr_mode}", "HDR 模式：{hdr_mode}")
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "metadata-floats: {metadata_float_count}",
                    "元数据浮点数数量：{metadata_float_count}"
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "gain-map-bytes: {gain_map_bytes}",
                    "Gain Map 字节数：{gain_map_bytes}"
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "manifest-entries: {manifest_entry_count}",
                    "清单项目数：{manifest_entry_count}"
                )
            )?;
            writeln!(
                output,
                "{}",
                message!(
                    language,
                    "local-hdr-info: {has_local_hdr_info}",
                    "Local HDR 信息：{has_local_hdr_info}"
                )
            )?;
        }
    }
    Ok(())
}

fn run_inspect(
    language: Language,
    input: PathBuf,
    json: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let inspection = match inspect_path(&input) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };

    let result = if json {
        serde_json::to_writer_pretty(&mut *stdout, &inspection)
            .map_err(io::Error::other)
            .and_then(|()| writeln!(stdout))
    } else {
        write_human(language, &inspection, stdout)
    };
    if let Err(error) = result {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: could not write output: {error}",
                "错误：无法写入输出：{error}"
            )
        );
        return CliOutcome::Failure;
    }
    CliOutcome::Success
}

/// Convert a standalone ISO dual-layer HEIF through the standard graph path.
fn convert_iso_heif(
    language: Language,
    source: &[u8],
    input: &Path,
    output: Option<&PathBuf>,
    request: ConversionRequest,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let output = output.cloned().unwrap_or_else(|| input.to_path_buf());
    let request = ConversionRequest {
        container: container_for_output(&output),
        ..request
    };
    let runtime = PortableRuntime::new();
    let receipt = match runtime.convert_iso_heif_file(source, &output, request, |_| {}) {
        Ok(receipt) => receipt,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };
    let printed = if output == input {
        writeln!(
            stdout,
            "{}",
            message!(
                language,
                "converted: {} (in place)",
                "已转换：{}（原地替换）",
                input.display()
            )
        )
    } else {
        writeln!(
            stdout,
            "{}",
            message!(
                language,
                "converted: {} -> {}",
                "已转换：{} -> {}",
                input.display(),
                output.display()
            )
        )
    };
    if let Some(line) = hdr_metadata_report(language, &receipt.plan.hdr_metadata) {
        let _ = writeln!(stdout, "{line}");
    }
    match printed {
        Ok(()) => CliOutcome::Success,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: could not write output: {error}",
                    "错误：无法写入输出：{error}"
                )
            );
            CliOutcome::Failure
        }
    }
}

/// Select the output container from the requested file extension.
///
/// Every other extension keeps the historical HEIF output, so an existing
/// command that writes an unusual suffix keeps its behavior.
fn container_for_output(output: &Path) -> xdremux_engine::OutputContainer {
    match output.extension().and_then(|value| value.to_str()) {
        Some(extension)
            if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") =>
        {
            xdremux_engine::OutputContainer::Jpeg
        }
        _ => xdremux_engine::OutputContainer::Heif,
    }
}

fn default_motion_photo_output(input: &Path, format: LivePhotoOutput) -> PathBuf {
    let extension = match format {
        LivePhotoOutput::Pair => "heic",
        LivePhotoOutput::Pvt => "pvt",
    };
    let base = input.with_extension(extension);
    let mut sequence = 1_u32;
    loop {
        let candidate = if sequence == 1 {
            base.clone()
        } else {
            let stem = base
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("capture");
            base.with_file_name(format!("{stem} ({sequence}).{extension}"))
        };
        if candidate != input && !candidate.exists() && !candidate.with_extension("mov").exists() {
            return candidate;
        }
        sequence = sequence.saturating_add(1);
    }
}

fn default_target_still_output(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("capture");
    let mut sequence = 1_u32;
    loop {
        let suffix = if sequence == 1 {
            String::new()
        } else {
            format!(" ({sequence})")
        };
        let candidate = input.with_file_name(format!("{stem}.xdremux{suffix}.heic"));
        if candidate != input && !candidate.exists() {
            return candidate;
        }
        sequence = sequence.saturating_add(1);
    }
}

fn default_google_motion_output(input: &Path, target: MotionOutputTarget) -> PathBuf {
    let extension = match target {
        MotionOutputTarget::GoogleJpeg => "jpg",
        MotionOutputTarget::GoogleHeic => "heic",
        _ => unreachable!("Google output naming requires a Google target"),
    };
    let stem = input
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("capture");
    let stem = stem.strip_suffix("MP").unwrap_or(stem);
    let mut sequence = 1_u32;
    loop {
        let candidate = if sequence == 1 {
            input.with_file_name(format!("{stem}MP.{extension}"))
        } else {
            input.with_file_name(format!("{stem} ({sequence})MP.{extension}"))
        };
        if candidate != input && !candidate.exists() {
            return candidate;
        }
        sequence = sequence.saturating_add(1);
    }
}

fn target_request(
    target: Option<ConversionTarget>,
    kind: TargetAssetKind,
    request: ConversionRequest,
) -> Result<ConversionRequest, String> {
    match target {
        Some(target) => target
            .apply_request(kind, request)
            .map_err(|reason| format!("{}: {reason}", target.name())),
        None => Ok(request),
    }
}

#[cfg(target_os = "macos")]
fn resolve_apple_adapter_executable() -> Result<PathBuf, String> {
    if let Some(raw) = std::env::var_os("XDREMUX_APPLE_ADAPTER") {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "XDREMUX_APPLE_ADAPTER does not point to a file: {}",
            path.display()
        ));
    }

    let executable = std::env::current_exe()
        .map_err(|error| format!("could not locate the xdremux executable: {error}"))?;
    let parent = executable
        .parent()
        .ok_or_else(|| "xdremux executable has no parent directory".to_owned())?;
    let candidates = [
        parent.join("xdremux-apple-adapter"),
        parent.join("../libexec/xdremux-apple-adapter"),
        parent.join("../Helpers/xdremux-apple-adapter"),
    ];
    candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .cloned()
        .ok_or_else(|| {
            format!(
                "Apple features require the bundled xdremux-apple-adapter; searched {}. Install it beside xdremux or set XDREMUX_APPLE_ADAPTER for a deployed helper",
                candidates
                    .iter()
                    .map(|candidate| candidate.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

fn emit_android_motion_receipt(
    language: Language,
    input: &Path,
    movie: Option<&Path>,
    receipt: AndroidMotionPhotoFileReceipt,
    json_report: bool,
    stdout: &mut impl Write,
) -> CliOutcome {
    if json_report {
        let resources = receipt
            .resources
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "source_role": item.source_role,
                    "mime": item.mime,
                    "vendor_role": item.vendor_role,
                    "byte_length": item.byte_length,
                    "operations": item.operations.iter().map(|operation| json!({
                        "disposition": operation.disposition,
                        "reason": operation.reason,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        let generated = receipt
            .conversion_report
            .resources
            .iter()
            .filter(|item| item.resource.is_none())
            .map(|item| {
                json!({
                    "disposition": format!("{:?}", item.disposition),
                    "reason": item.reason,
                })
            })
            .collect::<Vec<_>>();
        let document = json!({
            "input": input.display().to_string(),
            "companion_movie": movie.map(|path| path.display().to_string()),
            "output": receipt.output.display().to_string(),
            "target": format!("{:?}", receipt.conversion_report.target),
            "video_container_policy": match receipt.video_compatibility {
                MotionVideoCompatibility::Preserve => "preserve",
            },
            "video_brand_changed": receipt.video_brand_changed,
            "resources": resources,
            "generated": generated,
            "evidence": receipt.conversion_report.evidence.iter()
                .map(|item| format!("{item:?}")).collect::<Vec<_>>(),
            "pairing": format!("{:?}", receipt.conversion_report.pairing),
            "consumer_gallery_verified": false,
            "destination": receipt.vendor_metadata.destination,
            "container": receipt.vendor_metadata.container,
            "native_vendor_claim": receipt.vendor_metadata.native_vendor_claim,
            "carried_source_attributes": receipt.vendor_metadata.carried_attributes,
            "source_vendor_namespace_absent": receipt.vendor_metadata.namespace_absent,
            "not_carried": receipt.vendor_metadata.not_carried,
            "gaps": receipt.vendor_metadata.gaps,
            "exif_identifier_present": receipt.vendor_metadata.exif_identifier_present,
            "still_sdr_jpeg": receipt.still_sdr_jpeg,
            "omitted_resource_count": receipt.omitted_resource_count,
            "video_byte_length": receipt.vendor_metadata.video_byte_length,
            "motion_video_copies": 1,
        });
        if serde_json::to_writer_pretty(&mut *stdout, &document).is_err() {
            return CliOutcome::Failure;
        }
        return CliOutcome::from_success(writeln!(stdout).is_ok());
    }
    if writeln!(
        stdout,
        "{}",
        message!(
            language,
            "converted: {} -> {}",
            "已转换：{} -> {}",
            input.display(),
            receipt.output.display(),
        )
    )
    .is_err()
    {
        return CliOutcome::Failure;
    }
    let carried = if receipt.vendor_metadata.carried_attributes.is_empty() {
        message!(language, "none", "无")
    } else {
        receipt.vendor_metadata.carried_attributes.join(", ")
    };
    if writeln!(
        stdout,
        "{}",
        message!(
            language,
            "note: destination {0} wrote {1}; carried source attributes: {2}; native vendor support is not claimed; gallery playback is not device-verified",
            "提示：目标 {0} 写入 {1}；沿用的源字段：{2}；不声称厂商原生支持；相册播放未经真机验收",
            receipt.vendor_metadata.destination,
            receipt.vendor_metadata.container,
            carried,
        )
    )
    .is_ok()
    {
        CliOutcome::Success
    } else {
        CliOutcome::Failure
    }
}

fn print_target_preflight(
    language: Language,
    target: ConversionTarget,
    plan: TargetPreflight,
    stderr: &mut impl Write,
) {
    if let Some(reason) = plan.fallback {
        let requested = target.name();
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "warning: {requested} has no supported native output for this Motion Photo. Falling back to standard Android Motion Photo (android-standard). Target gallery playback is unverified.",
                "警告：{requested} 暂不支持将这份实况输出为原生格式。将回退到通用 Android Motion Photo（android-standard）。目标相册播放尚未验证。"
            )
        );
        let _ = writeln!(stderr, "{reason}");
    }
    let _ = writeln!(
        stderr,
        "{}",
        message!(language, "preflight: {0}", "预检：{0}", plan.destination)
    );
    let _ = writeln!(stderr, "{}", plan.player);
    for claim in plan.claims {
        let _ = writeln!(
            stderr,
            "- {0}: {1}: {2}",
            claim.subject,
            claim.level.label(),
            claim.detail
        );
    }
    let _ = writeln!(
        stderr,
        "{}",
        message!(language, "kept: {0}", "保留：{0}", plan.kept.join("; "))
    );
    let _ = writeln!(
        stderr,
        "{}",
        message!(
            language,
            "transcoded: {0}",
            "转码：{0}",
            if plan.transcoded.is_empty() {
                "none".to_owned()
            } else {
                plan.transcoded.join("; ")
            }
        )
    );
    let _ = writeln!(
        stderr,
        "{}",
        message!(
            language,
            "dropped: {0}",
            "损失：{0}",
            if plan.dropped.is_empty() {
                "none".to_owned()
            } else {
                plan.dropped.join("; ")
            }
        )
    );
    let _ = writeln!(stderr, "{}", plan.warning);
}

fn plan_cli_motion(
    language: Language,
    destination: ConversionTarget,
    explicit: Option<MotionOutputTarget>,
    heic: bool,
    harmony: bool,
    stderr: &mut impl Write,
) -> TargetPreflight {
    let plan = match explicit {
        Some(MotionOutputTarget::GoogleHeic) => {
            target_preflight(destination.android_motion_destination(true), true, false)
        }
        Some(MotionOutputTarget::GoogleJpeg) => explicit_jpeg_preflight(destination, heic),
        Some(MotionOutputTarget::ApplePair | MotionOutputTarget::ApplePvt) => {
            target_preflight(ConversionTarget::Apple, heic, false)
        }
        _ => return target_preflight(destination, heic, harmony),
    };
    let _ = writeln!(
        stderr,
        "{}",
        message!(
            language,
            "Using the explicitly requested Motion Photo format. Playback on the requested platform is unverified.",
            "将使用明确指定的实况格式。目标平台相册播放尚未验证。"
        )
    );
    if explicit == Some(MotionOutputTarget::GoogleHeic) {
        if let Some(reason) = target_preflight(destination, true, false).fallback {
            let _ = writeln!(stderr, "{reason}");
        }
    }
    plan
}

fn confirm_target(language: Language, accept: bool, stderr: &mut impl Write) -> CliOutcome {
    if accept {
        return CliOutcome::Success;
    }
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "Proceed with this unverified target? [y/N]",
                "仍要写入这个未经确认的目标吗？[y/N]"
            )
        );
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_ok() {
            let answer = answer.trim();
            if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
                return CliOutcome::Success;
            }
        }
    }
    let _ = writeln!(
        stderr,
        "{}",
        message!(
            language,
            "stopped before writing. Re-run with --accept-unverified-target to accept this risk in a non-interactive session. That option does not enable a missing encoder",
            "写入前已停止。非交互运行需要 --accept-unverified-target 才接受此风险。该选项不能启用尚不存在的编码器"
        )
    );
    CliOutcome::Failure
}

fn run_convert(
    language: Language,
    arguments: ConvertArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let selected_motion_target = arguments.motion_target.or_else(|| {
        arguments
            .target
            .and_then(|target| target.capabilities().motion)
    });
    if arguments.target.is_some_and(|target| !target.is_apple())
        && (arguments.product.apple_portrait
            || arguments.product.apple_portrait_oppo
            || arguments.product.apple_styles
            || arguments.product.apple_cinematic)
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: Apple editing features require --target apple",
                "错误：Apple 编辑功能需要 --target apple"
            )
        );
        return CliOutcome::Failure;
    }
    if (arguments.motion_video.is_some()
        && !matches!(
            selected_motion_target,
            Some(MotionOutputTarget::GoogleHeic | MotionOutputTarget::GoogleAuto)
        ))
        || ((arguments.motion_video_compat.is_some() || arguments.motion_report_json)
            && !matches!(
                selected_motion_target,
                Some(
                    MotionOutputTarget::GoogleAuto
                        | MotionOutputTarget::GoogleJpeg
                        | MotionOutputTarget::GoogleHeic
                )
            ))
    {
        let _ = writeln!(stderr, "{}", message!(language,
            "error: --motion-video requires google-heic; video compatibility and JSON reports require a Google target",
            "错误：--motion-video 必须使用 google-heic；视频兼容策略及 JSON 报告仅支持 Google 输出目标"));
        return CliOutcome::Failure;
    }
    if arguments.product.apple_cinematic && arguments.motion_target.is_some() {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --motion-target applies only to Motion Photo inputs",
                "错误：--motion-target 仅适用于 Motion Photo 输入"
            )
        );
        return CliOutcome::Failure;
    }
    if let Err(error) = reject_package_input(&arguments.input) {
        let _ = writeln!(
            stderr,
            "{}",
            message!(language, "error: {error}", "错误：{error}")
        );
        return CliOutcome::Failure;
    }
    if arguments.product.apple_cinematic {
        let options = arguments.cinematic_options();
        let output = arguments.output.unwrap_or_else(|| {
            let mut name = arguments
                .input
                .file_stem()
                .unwrap_or_default()
                .to_os_string();
            name.push(".xdremux.mov");
            arguments.input.with_file_name(name)
        });
        return run_cinematic_envelope(
            language,
            CinematicEnvelopeArgs {
                input: arguments.input,
                output,
                options,
            },
            stdout,
            stderr,
        );
    }
    let mut request = arguments.product.request();
    let apple_portrait = arguments.product.apple_portrait || arguments.product.apple_portrait_oppo;
    #[cfg(target_os = "macos")]
    let apple_portrait_profile = arguments.product.portrait_profile();
    let apple_styles = arguments.product.apple_styles;
    let motion_target = selected_motion_target;
    let motion_video = arguments.motion_video;
    let video_compatibility = arguments.motion_video_compat.unwrap_or_default();
    let motion_report_json = arguments.motion_report_json;
    let input = arguments.input;
    let output = arguments.output;
    let source = match fs::read(&input) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: could not read {}: {error}",
                    "错误：无法读取 {}：{error}",
                    input.display()
                )
            );
            return CliOutcome::Failure;
        }
    };

    let runtime = PortableRuntime::new();
    if arguments.target == Some(ConversionTarget::Huawei)
        && arguments.motion_target.is_none()
        && motion_video.is_none()
        && is_harmony_motion_photo(&source)
    {
        print_target_preflight(
            language,
            ConversionTarget::Huawei,
            target_preflight(ConversionTarget::Huawei, true, true),
            stderr,
        );
        if confirm_target(language, arguments.accept_unverified_target, stderr)
            != CliOutcome::Success
        {
            return CliOutcome::Failure;
        }
        let output = output.unwrap_or_else(|| {
            default_google_motion_output(&input, MotionOutputTarget::GoogleHeic)
        });
        return match runtime.convert_huawei_harmony_file(
            &source,
            &output,
            video_compatibility,
            arguments
                .target
                .map(VendorMetadataCarry::from_target)
                .unwrap_or_else(VendorMetadataCarry::legacy),
        ) {
            Ok(receipt) => emit_android_motion_receipt(
                language,
                &input,
                None,
                receipt,
                motion_report_json,
                stdout,
            ),
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
                CliOutcome::Failure
            }
        };
    }
    if let Some(movie_path) = motion_video {
        request = match target_request(arguments.target, TargetAssetKind::MotionPhoto, request) {
            Ok(request) => request,
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
                return CliOutcome::Failure;
            }
        };
        if apple_portrait || apple_styles || request.apple_features.any() {
            let _ = writeln!(stderr, "{}", message!(language,
                "error: Apple editing features cannot be combined with an Android Motion Photo output",
                "错误：Apple 编辑功能不能与 Android Motion Photo 输出组合"));
            return CliOutcome::Failure;
        }
        if let Err(error) = reject_package_input(&movie_path) {
            let _ = writeln!(stderr, "error: {error}");
            return CliOutcome::Failure;
        }
        if input == movie_path
            || (fs::canonicalize(&input).is_ok()
                && fs::canonicalize(&input).ok() == fs::canonicalize(&movie_path).ok())
        {
            let _ = writeln!(
                stderr,
                "error: Apple still and movie inputs must be distinct files"
            );
            return CliOutcome::Failure;
        }
        let movie = match fs::read(&movie_path) {
            Ok(value) => value,
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "error: could not read {}: {error}",
                    movie_path.display()
                );
                return CliOutcome::Failure;
            }
        };
        let target = MotionOutputTarget::GoogleHeic;
        if let Some(destination) = arguments.target {
            let plan = plan_cli_motion(
                language,
                destination,
                arguments.motion_target,
                true,
                false,
                stderr,
            );
            print_target_preflight(language, destination, plan, stderr);
            if confirm_target(language, arguments.accept_unverified_target, stderr)
                != CliOutcome::Success
            {
                return CliOutcome::Failure;
            }
        }
        let output = output.unwrap_or_else(|| default_google_motion_output(&input, target));
        return match runtime.convert_android_motion_photo_pair_file_with_carry(
            AndroidMotionPhotoPairSource {
                still: &source,
                movie: &movie,
                still_path: &input,
                movie_path: &movie_path,
            },
            &output,
            target,
            request,
            video_compatibility,
            arguments
                .target
                .map(|target| {
                    VendorMetadataCarry::from_target(target.android_motion_destination(true))
                })
                .unwrap_or_else(VendorMetadataCarry::legacy),
        ) {
            Ok(receipt) => emit_android_motion_receipt(
                language,
                &input,
                Some(&movie_path),
                receipt,
                motion_report_json,
                stdout,
            ),
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
                CliOutcome::Failure
            }
        };
    }

    let asset = match probe_bytes(&source) {
        Ok(value) => value,
        Err(error) => {
            if arguments.product.apple_portrait && !arguments.product.apple_portrait_oppo {
                if arguments.product.inference_backend == InferenceBackendPreference::Apple {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(
                            language,
                            "error: --inference-backend apple only supports OPPO Portrait ProXDR inputs; use --inference-backend auto or portable for ordinary still photos",
                            "错误：--inference-backend apple 仅支持 OPPO Portrait ProXDR 输入；普通静态照片请使用 --inference-backend auto 或 portable"
                        )
                    );
                    return CliOutcome::Failure;
                }
                let out_path = output.unwrap_or_else(|| default_target_still_output(&input));
                return run_portable_portrait_convert(
                    language,
                    &runtime,
                    &source,
                    &input,
                    &out_path,
                    &arguments.product,
                    stdout,
                    stderr,
                );
            }
            if apple_styles {
                if arguments.product.inference_backend == InferenceBackendPreference::Apple {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(
                            language,
                            "error: --inference-backend apple requires a ProXDR still or Motion Photo; use --inference-backend auto or portable for ISO HDR HEIC / Ultra HDR JPEG",
                            "错误：--inference-backend apple 需要 ProXDR 静态照片或 Motion Photo；ISO HDR HEIC / Ultra HDR JPEG 请使用 --inference-backend auto 或 portable"
                        )
                    );
                    return CliOutcome::Failure;
                }
                let out_path = output.unwrap_or_else(|| default_target_still_output(&input));
                return run_portable_styles_convert(
                    language,
                    &runtime,
                    &source,
                    &input,
                    &out_path,
                    &arguments.product,
                    stdout,
                    stderr,
                );
            }
            // A standalone ISO dual-layer HEIF has no vendor extension block,
            // so vendor detection fails before the standard graph is tried.
            if xdremux_runtime::analyze_iso_heif(&source).is_ok() {
                return convert_iso_heif(
                    language,
                    &source,
                    &input,
                    output.as_ref(),
                    request,
                    stdout,
                    stderr,
                );
            }
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };
    let result = match &asset {
        SourceAsset::MotionPhoto { .. } => {
            request = match target_request(arguments.target, TargetAssetKind::MotionPhoto, request)
            {
                Ok(request) => request,
                Err(error) => {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(language, "error: {error}", "错误：{error}")
                    );
                    return CliOutcome::Failure;
                }
            };
            if apple_portrait {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "error: Apple Portrait requires a ProXDR still",
                        "错误：Apple Portrait 需要 ProXDR 静态照片"
                    )
                );
                return CliOutcome::Failure;
            }
            if let Some(destination) = arguments.target {
                let heic =
                    motion_still_encoding(&source, &asset) == Some(MotionStillEncoding::Heic);
                let plan = plan_cli_motion(
                    language,
                    destination,
                    arguments.motion_target,
                    heic,
                    false,
                    stderr,
                );
                print_target_preflight(language, destination, plan, stderr);
                if confirm_target(language, arguments.accept_unverified_target, stderr)
                    != CliOutcome::Success
                {
                    return CliOutcome::Failure;
                }
            }
            let resolved_motion_target = match motion_target {
                Some(target) => match resolve_motion_output_target(target, &source, &asset) {
                    Ok(target) => Some(target),
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(language, "error: {error}", "错误：{error}")
                        );
                        return CliOutcome::Failure;
                    }
                },
                None => None,
            };
            if let Some(
                target @ (MotionOutputTarget::GoogleJpeg | MotionOutputTarget::GoogleHeic),
            ) = resolved_motion_target
            {
                let target_is_heic = target == MotionOutputTarget::GoogleHeic;
                let output = output.unwrap_or_else(|| default_google_motion_output(&input, target));
                return match runtime.convert_android_motion_photo_file_with_carry(
                    &source,
                    &input,
                    &output,
                    target,
                    request,
                    video_compatibility,
                    arguments
                        .target
                        .map(|target| {
                            VendorMetadataCarry::from_target(
                                target.android_motion_destination(target_is_heic),
                            )
                        })
                        .unwrap_or_else(VendorMetadataCarry::legacy),
                ) {
                    Ok(receipt) => emit_android_motion_receipt(
                        language,
                        &input,
                        None,
                        receipt,
                        motion_report_json,
                        stdout,
                    ),
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(language, "error: {error}", "错误：{error}")
                        );
                        CliOutcome::Failure
                    }
                };
            }
            if let Some(target) = resolved_motion_target {
                request.live_photo_output = match target {
                    MotionOutputTarget::ApplePair => LivePhotoOutput::Pair,
                    MotionOutputTarget::ApplePvt => LivePhotoOutput::Pvt,
                    _ => unreachable!(),
                };
            }
            let output = output
                .unwrap_or_else(|| default_motion_photo_output(&input, request.live_photo_output));
            let converted = if apple_styles {
                #[cfg(target_os = "macos")]
                {
                    match resolve_apple_adapter_executable() {
                        Ok(adapter) => runtime.convert_apple_live_styles_file(
                            &adapter, &source, &input, &output, request,
                        ),
                        Err(error) => {
                            let _ = writeln!(
                                stderr,
                                "{}",
                                message!(language, "error: {error}", "错误：{error}")
                            );
                            return CliOutcome::Failure;
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(
                            language,
                            "error: Live Photo Styles requires the Apple adapter",
                            "错误：实况风格需要 Apple 适配器"
                        )
                    );
                    return CliOutcome::Failure;
                }
            } else {
                runtime.convert_motion_photo_file_with_request(&source, &input, &output, request)
            };
            match converted {
                Ok(receipt) => {
                    let omitted = receipt.omitted_resource_count();
                    if omitted > 0 {
                        let _ = writeln!(
                            stdout,
                            "{}", message!(language, "note: {omitted} source resources remain only in the original input", "提示：{omitted} 项源资源仅保留在原始输入中")
                        );
                    }
                    if let Some(package) = &receipt.package {
                        return match writeln!(
                            stdout,
                            "{}",
                            message!(
                                language,
                                "converted: {} -> {}",
                                "已转换：{} -> {}",
                                input.display(),
                                package.display()
                            )
                        ) {
                            Ok(()) => CliOutcome::Success,
                            Err(_) => CliOutcome::Failure,
                        };
                    }
                    writeln!(
                        stdout,
                        "{}",
                        message!(
                            language,
                            "converted: {} -> {} + {}",
                            "已转换：{} -> {} + {}",
                            input.display(),
                            receipt.image.display(),
                            receipt.video.display()
                        )
                    )
                }
                Err(error) => {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(language, "error: {error}", "错误：{error}")
                    );
                    return CliOutcome::Failure;
                }
            }
        }
        SourceAsset::ProXdr { .. } => {
            if arguments.motion_target.is_some()
                || arguments.motion_video_compat.is_some()
                || arguments.motion_report_json
            {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "error: --motion-target applies only to Motion Photo inputs",
                        "错误：--motion-target 仅适用于 Motion Photo 输入"
                    )
                );
                return CliOutcome::Failure;
            }
            request = match target_request(arguments.target, TargetAssetKind::ProXdr, request) {
                Ok(request) => request,
                Err(error) => {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(language, "error: {error}", "错误：{error}")
                    );
                    return CliOutcome::Failure;
                }
            };
            if let Some(path) = &output {
                if let Err(error) = xdremux_runtime::validate_still_output_path(path) {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(language, "error: {error}", "错误：{error}")
                    );
                    return CliOutcome::Failure;
                }
            }
            let output = output.unwrap_or_else(|| {
                if arguments.target.is_some() {
                    default_target_still_output(&input)
                } else {
                    input.clone()
                }
            });
            let request = ConversionRequest {
                container: container_for_output(&output),
                ..request
            };
            if apple_portrait {
                let use_portable = match arguments.product.should_use_portable_for_proxdr() {
                    Ok(value) => value,
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(language, "error: {error}", "错误：{error}")
                        );
                        return CliOutcome::Failure;
                    }
                };
                if use_portable {
                    return run_portable_portrait_convert(
                        language,
                        &runtime,
                        &source,
                        &input,
                        &output,
                        &arguments.product,
                        stdout,
                        stderr,
                    );
                }
                #[cfg(target_os = "macos")]
                {
                    let adapter = match resolve_apple_adapter_executable() {
                        Ok(path) => path,
                        Err(error) => {
                            let _ = writeln!(
                                stderr,
                                "{}",
                                message!(language, "error: {error}", "错误：{error}")
                            );
                            return CliOutcome::Failure;
                        }
                    };
                    match runtime.convert_apple_portrait_file_with_profile(
                        &adapter,
                        &source,
                        &output,
                        apple_portrait_profile,
                    ) {
                        Ok(receipt) if receipt.output == input => {
                            writeln!(
                                stdout,
                                "{}",
                                message!(
                                    language,
                                    "converted: {} (in place)",
                                    "已转换：{}（原地替换）",
                                    input.display()
                                )
                            )
                        }
                        Ok(receipt) => writeln!(
                            stdout,
                            "{}",
                            message!(
                                language,
                                "converted: {} -> {}",
                                "已转换：{} -> {}",
                                input.display(),
                                receipt.output.display()
                            )
                        ),
                        Err(error) => {
                            let _ = writeln!(
                                stderr,
                                "{}",
                                message!(language, "error: {error}", "错误：{error}")
                            );
                            return CliOutcome::Failure;
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                unreachable!("non-macOS Portrait routes to portable backend above")
            } else if apple_styles {
                let use_portable = match arguments.product.should_use_portable_for_proxdr() {
                    Ok(value) => value,
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(language, "error: {error}", "错误：{error}")
                        );
                        return CliOutcome::Failure;
                    }
                };
                if use_portable {
                    return run_portable_styles_convert(
                        language,
                        &runtime,
                        &source,
                        &input,
                        &output,
                        &arguments.product,
                        stdout,
                        stderr,
                    );
                }
                #[cfg(target_os = "macos")]
                {
                    let adapter = match resolve_apple_adapter_executable() {
                        Ok(path) => path,
                        Err(error) => {
                            let _ = writeln!(
                                stderr,
                                "{}",
                                message!(language, "error: {error}", "错误：{error}")
                            );
                            return CliOutcome::Failure;
                        }
                    };
                    match runtime.convert_apple_photographic_styles_file(&adapter, &source, &output)
                    {
                        Ok(receipt) if receipt.output == input => {
                            writeln!(
                                stdout,
                                "{}",
                                message!(
                                    language,
                                    "converted: {} (in place)",
                                    "已转换：{}（原地替换）",
                                    input.display()
                                )
                            )
                        }
                        Ok(receipt) => writeln!(
                            stdout,
                            "{}",
                            message!(
                                language,
                                "converted: {} -> {}",
                                "已转换：{} -> {}",
                                input.display(),
                                receipt.output.display()
                            )
                        ),
                        Err(error) => {
                            let _ = writeln!(
                                stderr,
                                "{}",
                                message!(language, "error: {error}", "错误：{error}")
                            );
                            return CliOutcome::Failure;
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                unreachable!("non-macOS Styles routes to portable backend above")
            } else {
                let receipt = match runtime.convert_proxdr_file(&source, &output, request, |_| {}) {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(language, "error: {error}", "错误：{error}")
                        );
                        return CliOutcome::Failure;
                    }
                };
                let printed = if output == input {
                    writeln!(
                        stdout,
                        "{}",
                        message!(
                            language,
                            "converted: {} (in place)",
                            "已转换：{}（原地替换）",
                            input.display()
                        )
                    )
                } else {
                    writeln!(
                        stdout,
                        "{}",
                        message!(
                            language,
                            "converted: {} -> {}",
                            "已转换：{} -> {}",
                            input.display(),
                            output.display()
                        )
                    )
                };
                if let Some(line) = hdr_metadata_report(language, &receipt.plan.hdr_metadata) {
                    let _ = writeln!(stdout, "{line}");
                }
                printed
            }
        }
    };
    if let Err(error) = result {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: could not write output: {error}",
                "错误：无法写入输出：{error}"
            )
        );
        return CliOutcome::Failure;
    }
    CliOutcome::Success
}

fn run_cinematic_envelope(
    language: Language,
    arguments: CinematicEnvelopeArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    #[cfg(target_os = "macos")]
    {
        let adapter = match resolve_apple_adapter_executable() {
            Ok(path) => path,
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
                return CliOutcome::Failure;
            }
        };
        match PortableRuntime::new().generate_cinematic_envelope_file(
            adapter,
            &arguments.input,
            &arguments.output,
            &arguments.options,
        ) {
            Ok(receipt) => {
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "created: {}",
                        "已创建：{}",
                        receipt.output.display()
                    )
                );
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "processed-frames: {}",
                        "已处理帧数：{}",
                        receipt.processed_frames
                    )
                );
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "focal-length-35mm: {}",
                        "35mm 等效焦距：{}",
                        receipt.focal_length_35mm
                    )
                );
                if let Some(estimate) = &receipt.camera_estimate {
                    let _ = writeln!(
                        stdout,
                        "camera-estimator: {} ({} samples)",
                        estimate.estimator, estimate.sample_count
                    );
                }
                let _ = writeln!(
                    stdout,
                    "focal-length-source: {}",
                    receipt.focal_length_source.as_str()
                );
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(language, "aperture: {}", "光圈：{}", receipt.aperture)
                );
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "raster-disparity-track: {}",
                        "光栅视差轨道：{}",
                        receipt.disparity_track_written
                    )
                );
                CliOutcome::Success
            }
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(language, "error: {error}", "错误：{error}")
                );
                CliOutcome::Failure
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (
            arguments.input,
            arguments.output,
            &arguments.options,
            stdout,
        );
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --apple-cinematic requires macOS and Apple's Cinematic frameworks",
                "错误：--apple-cinematic 需要 macOS 和 Apple Cinematic 框架"
            )
        );
        CliOutcome::Failure
    }
}

fn is_hidden_batch_artifact(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with('.'))
}

fn is_supported_batch_candidate(path: &Path, cinematic: bool) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            let extension = extension.to_ascii_lowercase();
            if cinematic {
                matches!(extension.as_str(), "mov" | "mp4" | "m4v" | "avi" | "mkv")
            } else {
                matches!(extension.as_str(), "heic" | "heif" | "jpg" | "jpeg")
            }
        })
}

fn is_generated_batch_output(path: &Path) -> bool {
    path.file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| {
            let stem = stem.strip_suffix("MP").unwrap_or(stem);
            stem.ends_with(".xdremux")
                || stem.rsplit_once(".xdremux (").is_some_and(|(_, suffix)| {
                    suffix
                        .strip_suffix(')')
                        .is_some_and(|value| value.parse::<u32>().is_ok())
                })
        })
}

fn discover_directory(
    root: &Path,
    recursive: bool,
    cinematic: bool,
    inputs: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory).map_err(|error| {
            format!(
                "could not read input directory {}: {error}",
                directory.display()
            )
        })?;
        let mut entries = entries
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| {
                format!(
                    "could not enumerate input directory {}: {error}",
                    directory.display()
                )
            })?;
        entries.sort_by_key(|entry| entry.path());

        for entry in entries {
            let file_type = entry.file_type().map_err(|error| {
                format!(
                    "could not inspect directory entry {}: {error}",
                    entry.path().display()
                )
            })?;
            let path = entry.path();
            if is_hidden_batch_artifact(&path)
                || (file_type.is_dir()
                    && path
                        .extension()
                        .is_some_and(|value| value.eq_ignore_ascii_case("pvt")))
            {
                continue;
            }
            if file_type.is_file() {
                if is_supported_batch_candidate(&path, cinematic)
                    && !is_generated_batch_output(&path)
                {
                    inputs.push(path);
                }
            } else if recursive && file_type.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

fn discover_batch_inputs(arguments: &BatchArgs) -> Result<Vec<PathBuf>, String> {
    if arguments.inputs.is_empty() && arguments.input_dirs.is_empty() {
        return Err("batch requires at least one --input or --input-dir".to_owned());
    }

    let mut inputs = Vec::new();
    for path in &arguments.inputs {
        reject_package_input(path)?;
        if !path.is_file() {
            return Err(format!("input file not found: {}", path.display()));
        }
        inputs.push(path.clone());
    }

    for directory in &arguments.input_dirs {
        reject_package_input(directory)?;
        if !directory.is_dir() {
            return Err(format!(
                "input directory not found: {}",
                directory.display()
            ));
        }
        discover_directory(
            directory,
            arguments.recursive,
            arguments.product.apple_cinematic,
            &mut inputs,
        )?;
    }

    inputs.sort();
    let mut seen = BTreeSet::new();
    let mut unique = Vec::with_capacity(inputs.len());
    for path in inputs {
        let identity = fs::canonicalize(&path)
            .map_err(|error| format!("could not resolve input {}: {error}", path.display()))?;
        if seen.insert(identity) {
            unique.push(path);
        }
    }
    if unique.is_empty() {
        return Err("batch discovery found no supported input files".to_owned());
    }
    Ok(unique)
}

fn reject_package_input(path: &Path) -> Result<(), String> {
    let in_package = |path: &Path| {
        path.ancestors().any(|ancestor| {
            ancestor
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("pvt"))
        })
    };
    if in_package(path) || fs::canonicalize(path).is_ok_and(|path| in_package(&path)) {
        return Err(format!(
            "PVT packages are output/validation containers, not conversion inputs: {}",
            path.display()
        ));
    }
    Ok(())
}

fn batch_kind_name(kind: BatchAssetKind) -> &'static str {
    match kind {
        BatchAssetKind::ProXdr => "pro-xdr",
        BatchAssetKind::LivePhoto => "live-photo",
        BatchAssetKind::AndroidMotionPhoto => "motion-photo",
        BatchAssetKind::Cinematic => "cinematic",
    }
}

fn batch_disposition_name(disposition: BatchSuccessDisposition) -> &'static str {
    disposition.as_str()
}

fn path_json(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn human_batch_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

const BATCH_RECEIPT_SCHEMA_VERSION: u32 = 1;

fn run_batch(
    language: Language,
    arguments: BatchArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let selected_motion_target = arguments.motion_target.or_else(|| {
        arguments
            .target
            .and_then(|target| target.capabilities().motion)
    });
    if arguments.target.is_some_and(|target| !target.is_apple())
        && (arguments.product.apple_portrait
            || arguments.product.apple_portrait_oppo
            || arguments.product.apple_styles
            || arguments.product.apple_cinematic)
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: Apple editing features require --target apple",
                "错误：Apple 编辑功能需要 --target apple"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.motion_video_compat.is_some()
        && !matches!(
            selected_motion_target,
            Some(
                MotionOutputTarget::GoogleAuto
                    | MotionOutputTarget::GoogleJpeg
                    | MotionOutputTarget::GoogleHeic
            )
        )
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --motion-video-compat requires a Google Motion Photo target",
                "错误：--motion-video-compat 需要 Google Motion Photo 输出目标"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.product.apple_cinematic && arguments.motion_target.is_some() {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --motion-target cannot be combined with --apple-cinematic",
                "错误：--motion-target 不能与 --apple-cinematic 组合"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.product.apple_cinematic
        && (arguments.resume
            || arguments.skip_existing
            || arguments.checkpoint.is_some()
            || arguments.categorize)
    {
        let _ = writeln!(
            stderr,
            "{}", message!(language, "error: --apple-cinematic does not support photo categorization or Live Photo checkpoint/resume options", "错误：--apple-cinematic 不支持照片分类或 Live Photo 检查点/恢复选项")
        );
        return CliOutcome::Usage;
    }
    let inputs = match discover_batch_inputs(&arguments) {
        Ok(inputs) => inputs,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Usage;
        }
    };
    if let Some(destination) = arguments.target {
        let mut sources = std::collections::BTreeSet::new();
        for bytes in inputs.iter().filter_map(|input| fs::read(input).ok()) {
            if arguments.motion_target.is_none()
                && destination == ConversionTarget::Huawei
                && is_harmony_motion_photo(&bytes)
            {
                sources.insert((true, true));
            } else if let Ok(asset @ SourceAsset::MotionPhoto { .. }) = probe_bytes(&bytes) {
                let heic = motion_still_encoding(&bytes, &asset) == Some(MotionStillEncoding::Heic);
                sources.insert((heic, false));
            }
        }
        let mut requires_confirmation = false;
        for (heic, harmony) in sources {
            let plan = plan_cli_motion(
                language,
                destination,
                arguments.motion_target,
                heic,
                harmony,
                stderr,
            );
            requires_confirmation |= plan.requires_confirmation;
            print_target_preflight(language, destination, plan, stderr);
        }
        if requires_confirmation
            && confirm_target(language, arguments.accept_unverified_target, stderr)
                != CliOutcome::Success
        {
            return CliOutcome::Failure;
        }
    }
    let reuse_existing = arguments.skip_existing || arguments.resume;
    let checkpoint_path = if arguments.product.apple_cinematic {
        None
    } else {
        motion_photo_checkpoint_path(
            arguments.output_dir.as_deref(),
            arguments.checkpoint.as_deref(),
        )
    };
    if reuse_existing && checkpoint_path.is_none() {
        let _ = writeln!(stderr, "{}", message!(language, "error: --skip-existing/--resume requires --output-dir or --checkpoint for durable provenance", "错误：--skip-existing/--resume 需要 --output-dir 或 --checkpoint 来保存持久化来源记录"));
        return CliOutcome::Usage;
    }
    let plan_options = BatchPlanOptions {
        output_dir: arguments.output_dir.clone(),
        checkpoint_path: checkpoint_path.clone(),
        reuse_existing,
        categorize_output: arguments.categorize,
        cinematic_output: arguments.product.apple_cinematic,
        photographic_styles: arguments.product.apple_styles,
        live_photo_output: match arguments.motion_target {
            Some(MotionOutputTarget::ApplePvt) => LivePhotoOutput::Pvt,
            Some(MotionOutputTarget::ApplePair) => LivePhotoOutput::Pair,
            _ => arguments.product.live_photo_output,
        },
        motion_target: selected_motion_target,
        motion_video_compatibility: arguments.motion_video_compat.unwrap_or_default(),
        target: arguments.target,
    };
    let items = match plan_batch_items(&inputs, &plan_options) {
        Ok(items) => items,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Usage;
        }
    };

    let runtime = PortableRuntime::new();
    let apple_adapter_executable = if arguments.product.apple_portrait
        || arguments.product.apple_portrait_oppo
        || arguments.product.apple_styles
        || arguments.product.apple_cinematic
    {
        #[cfg(target_os = "macos")]
        {
            match resolve_apple_adapter_executable() {
                Ok(path) => Some(path),
                Err(error) => {
                    let _ = writeln!(
                        stderr,
                        "{}",
                        message!(language, "error: {error}", "错误：{error}")
                    );
                    return CliOutcome::Failure;
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = writeln!(stderr, "{}", message!(language, "error: Apple feature intents require macOS ImageIO/Vision/Core Image capabilities", "错误：Apple 功能需要 macOS ImageIO/Vision/Core Image 能力"));
            return CliOutcome::Failure;
        }
    } else {
        None
    };
    let execution_options = BatchExecutionOptions {
        checkpoint_path,
        reuse_existing,
        jobs: arguments.jobs,
        apple_adapter_executable,
        motion_target: selected_motion_target,
        target: arguments.target,
        motion_video_compatibility: arguments.motion_video_compat.unwrap_or_default(),
    };
    let mut request = arguments.product.request();
    request.live_photo_output = plan_options.live_photo_output;
    let receipt = runtime.convert_batch_with_options_and_apple_profiles(
        items,
        request,
        &execution_options,
        arguments.product.portrait_profile(),
        arguments.product.cinematic_options(),
    );

    if arguments.json {
        let successes = receipt
            .successes
            .iter()
            .map(|success| {
                json!({
                    "input": path_json(&success.input),
                    "kind": batch_kind_name(success.kind),
                    "status": batch_disposition_name(success.disposition),
                    "outputs": success.outputs.iter().map(|path| path_json(path)).collect::<Vec<_>>(),
                    "omitted_resource_count": success.omitted_resource_count,
                })
            })
            .collect::<Vec<_>>();
        let failures = receipt
            .failures
            .iter()
            .map(|failure| {
                json!({
                    "input": path_json(&failure.input),
                    "output": path_json(&failure.output),
                    "error": failure.error.as_str(),
                    "published_outputs": failure.published_outputs.iter().map(|path| path_json(path)).collect::<Vec<_>>(),
                    "published_unrecorded": failure.published_unrecorded,
                })
            })
            .collect::<Vec<_>>();
        let value = json!({
            "schema_version": BATCH_RECEIPT_SCHEMA_VERSION,
            "command": "batch",
            "processed": receipt.processed(),
            "succeeded": receipt.succeeded(),
            "skipped_existing": receipt.skipped_existing(),
            "failed": receipt.failed(),
            "successes": successes,
            "failures": failures,
        });
        match serde_json::to_writer_pretty(&mut *stdout, &value)
            .map_err(io::Error::other)
            .and_then(|()| writeln!(stdout))
        {
            Ok(()) => {}
            Err(error) => {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "error: could not write batch JSON: {error}",
                        "错误：无法写入 batch JSON：{error}"
                    )
                );
                return CliOutcome::Failure;
            }
        }
    } else {
        for success in &receipt.successes {
            if let Some(omitted) = success.omitted_resource_count.filter(|count| *count > 0) {
                let _ = writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "note: {}: {omitted} source resources remain only in the original input",
                        "提示：{}：{omitted} 项源资源仅保留在原始输入中",
                        success.input.display()
                    )
                );
            }
            let outputs = success
                .outputs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(" + ");
            let _ = writeln!(
                stdout,
                "{}",
                message!(
                    language,
                    "converted: {} -> {outputs}",
                    "已转换：{} -> {outputs}",
                    success.input.display()
                )
            );
        }
        for failure in &receipt.failures {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: failed: {}: {}",
                    "错误：转换失败：{}：{}",
                    human_batch_name(&failure.input),
                    failure.error
                )
            );
            if !failure.published_outputs.is_empty() {
                let paths = failure
                    .published_outputs
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" + ");
                let note = if failure.published_unrecorded {
                    message!(
                        language,
                        "published; checkpoint commit failed",
                        "已发布，检查点提交失败"
                    )
                } else {
                    message!(language, "partial publication", "已部分发布")
                };
                let _ = writeln!(stderr, "{note}: {paths}");
            }
        }
        let _ = writeln!(
            stdout,
            "{}",
            message!(
                language,
                "batch: {} processed, {} succeeded, {} failed",
                "批处理：已处理 {} 项，成功 {} 项，失败 {} 项",
                receipt.processed(),
                receipt.succeeded(),
                receipt.failed()
            )
        );
    }

    CliOutcome::from_success(receipt.is_success())
}

pub fn run_from<I, S>(args: I, stdout: &mut impl Write, stderr: &mut impl Write) -> u8
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args = args.into_iter().map(Into::into).collect::<Vec<_>>();
    let language = i18n::resolve(&args, |name| std::env::var_os(name));
    if args.is_empty() {
        return write_root_help(language, stdout).exit_code();
    }
    let cli = match parse_cli_language(args, language) {
        Ok(cli) => cli,
        Err(error) => return write_clap_error(language, error, stdout, stderr).exit_code(),
    };
    let language = cli.lang.unwrap_or(language);
    let outcome = match cli.command {
        RootCommand::DngStyles(arguments) => {
            #[cfg(target_os = "macos")]
            let result = {
                let options = if arguments.uses_portable_texture() {
                    if arguments.allow_research_models {
                        let _ = writeln!(
                            stderr,
                            "{}",
                            message!(
                                language,
                                "warning: --allow-research-models enabled; user-supplied research-only weights are for non-commercial research use only",
                                "警告：已启用 --allow-research-models；用户自备的研究用途模型权重仅供非商业研究使用"
                            )
                        );
                    }
                    PortableInferConfig::discover(
                        arguments.models_dir.as_deref(),
                        arguments.model_profile,
                        arguments.allow_research_models,
                    )
                    .map(|infer| xdremux_runtime::DngStylesOptions {
                        texture_backend: xdremux_runtime::DngTextureBackend::Portable(infer),
                    })
                    .map_err(|error| error.to_string())
                } else {
                    Ok(xdremux_runtime::DngStylesOptions {
                        texture_backend: xdremux_runtime::DngTextureBackend::Apple,
                    })
                };
                options.and_then(|options| {
                    resolve_apple_adapter_executable().and_then(|executable| {
                        xdremux_runtime::generate_dng_styles_with_options(
                            &executable,
                            &arguments.input,
                            &arguments.output,
                            &options,
                        )
                        .map_err(|error| error.to_string())
                    })
                })
            };
            #[cfg(not(target_os = "macos"))]
            let result: Result<(), String> = {
                let _ = (&arguments.input, arguments.uses_portable_texture());
                Err("DNG Styles requires the macOS Apple adapter".into())
            };
            match result {
                Ok(()) => CliOutcome::from_success(
                    writeln!(stdout, "{}", arguments.output.display()).is_ok(),
                ),
                Err(error) => {
                    let _ = writeln!(stderr, "{error}");
                    CliOutcome::Failure
                }
            }
        }
        RootCommand::HdrLook(arguments) => hdr_look::run(language, arguments, stdout, stderr),
        RootCommand::ReconstructStyles(arguments) => {
            reconstruct_styles::run(arguments, stdout, stderr)
        }
        RootCommand::Inspect(arguments) => {
            run_inspect(language, arguments.input, arguments.json, stdout, stderr)
        }
        RootCommand::Convert(arguments) => run_convert(language, arguments, stdout, stderr),
        RootCommand::Batch(arguments) => run_batch(language, arguments, stdout, stderr),
        RootCommand::Categorize(arguments) => categorize::run(language, arguments, stdout, stderr),
        RootCommand::Validate(arguments) => validate::run(language, arguments, stdout, stderr),
        RootCommand::Models(arguments) => models::run(language, arguments, stdout, stderr),
    };
    outcome.exit_code()
}

#[allow(clippy::too_many_arguments)]
fn run_portable_portrait_convert(
    language: Language,
    runtime: &PortableRuntime,
    source: &[u8],
    input: &Path,
    output: &Path,
    product: &ProductConversionArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    if product.allow_research_models {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "warning: --allow-research-models enabled; user-supplied research-only weights (such as Depth Pro 2) are for non-commercial research use only",
                "警告：已启用 --allow-research-models；用户自备的研究用途模型权重（如 Depth Pro 2）仅供非商业研究使用"
            )
        );
    }
    let infer = match PortableInferConfig::discover(
        product.models_dir.as_deref(),
        product.model_profile,
        product.allow_research_models,
    ) {
        Ok(cfg) => cfg,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };
    let options = PortablePortraitOptions {
        infer,
        focus_point: product.focus_point,
        simulated_aperture: product.portrait_aperture,
    };
    match runtime.convert_portable_portrait_file(source, output, &options) {
        Ok(receipt) => {
            let res = if receipt.output == input {
                writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "converted: {} (in place, backend=portable provider={} evidence={})",
                        "已转换：{}（原地替换，后端=portable 执行={} 证据={}）",
                        input.display(),
                        receipt.execution_provider,
                        receipt.evidence_class.as_str()
                    )
                )
            } else {
                writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "converted: {} -> {} (backend=portable provider={} evidence={})",
                        "已转换：{} -> {}（后端=portable 执行={} 证据={}）",
                        input.display(),
                        receipt.output.display(),
                        receipt.execution_provider,
                        receipt.evidence_class.as_str()
                    )
                )
            };
            CliOutcome::from_success(res.is_ok())
        }
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            CliOutcome::Failure
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_portable_styles_convert(
    language: Language,
    runtime: &PortableRuntime,
    source: &[u8],
    input: &Path,
    output: &Path,
    product: &ProductConversionArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    if product.allow_research_models {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "warning: --allow-research-models enabled; user-supplied research-only weights are for non-commercial research use only",
                "警告：已启用 --allow-research-models；用户自备的研究用途模型权重仅供非商业研究使用"
            )
        );
    }
    let infer = match PortableInferConfig::discover(
        product.models_dir.as_deref(),
        product.model_profile,
        product.allow_research_models,
    ) {
        Ok(cfg) => cfg,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Failure;
        }
    };
    let options = PortableStylesOptions { infer };
    match runtime.convert_portable_photographic_styles_file(source, output, &options) {
        Ok(receipt) => {
            let res = if receipt.output == input {
                writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "converted: {} (in place, backend=portable provider={} people={} evidence={})",
                        "已转换：{}（原地替换，后端=portable 执行={} 人物={} 证据={}）",
                        input.display(),
                        receipt.execution_provider,
                        receipt.texture_person_count,
                        receipt.evidence_class.as_str()
                    )
                )
            } else {
                writeln!(
                    stdout,
                    "{}",
                    message!(
                        language,
                        "converted: {} -> {} (backend=portable provider={} people={} evidence={})",
                        "已转换：{} -> {}（后端=portable 执行={} 人物={} 证据={}）",
                        input.display(),
                        receipt.output.display(),
                        receipt.execution_provider,
                        receipt.texture_person_count,
                        receipt.evidence_class.as_str()
                    )
                )
            };
            CliOutcome::from_success(res.is_ok())
        }
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            CliOutcome::Failure
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn parse(args: &[&str]) -> Cli {
        parse_cli(args.iter().map(OsString::from)).expect("arguments should parse")
    }

    fn unique_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time must be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "xdremux-cli-{label}-{}-{stamp}",
            std::process::id()
        ))
    }

    #[test]
    fn no_arguments_prints_help() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(Vec::<&str>::new(), &mut stdout, &mut stderr), 0);
        let output = String::from_utf8(stdout).unwrap();
        assert!(output.contains("Commands:"));
        assert!(output.contains("inspect"));
        assert!(output.contains("convert"));
        assert!(output.contains("batch"));
        assert!(output.contains("categorize"));
        assert!(stderr.is_empty());
    }

    #[test]
    fn inspect_requires_exactly_one_input() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(["inspect"], &mut stdout, &mut stderr), 2);
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr).unwrap().contains("<INPUT>"));
    }

    #[test]
    fn double_dash_allows_paths_that_start_with_dash() {
        let command = parse(&["inspect", "--", "-capture.jpg"]);
        let RootCommand::Inspect(arguments) = command.command else {
            panic!("expected inspect command");
        };
        assert_eq!(arguments.input, PathBuf::from("-capture.jpg"));
        assert!(!arguments.json);
    }

    #[test]
    fn convert_defaults_to_in_place_publication() {
        let command = parse(&["convert", "--input", "capture.heic"]);
        let RootCommand::Convert(arguments) = command.command else {
            panic!("expected convert command");
        };
        assert_eq!(arguments.input, PathBuf::from("capture.heic"));
        assert_eq!(arguments.output, None);
        assert!(!arguments.product.oppo_compatible);
    }

    #[test]
    fn convert_accepts_oppo_gallery_product_intent() {
        let command = parse(&["convert", "--input", "capture.heic", "--oppo-compatible"]);
        let RootCommand::Convert(arguments) = command.command else {
            panic!("expected convert command");
        };
        assert!(arguments.product.oppo_compatible);
        let request = arguments.product.request();
        assert!(request.requests_oppo_gallery_compatibility());
    }

    #[test]
    fn destination_target_accepts_explicit_motion_format_on_convert_and_batch() {
        for command in ["convert", "batch"] {
            let parsed = parse(&[
                command,
                "--input",
                "capture.heic",
                "--target",
                "google",
                "--motion-target",
                "google-heic",
            ]);
            let (target, motion_target) = match parsed.command {
                RootCommand::Convert(args) => (args.target, args.motion_target),
                RootCommand::Batch(args) => (args.target, args.motion_target),
                _ => unreachable!(),
            };
            assert_eq!(target, Some(ConversionTarget::AndroidStandard));
            assert_eq!(motion_target, Some(MotionOutputTarget::GoogleHeic));
            for conflicting in [["--live-photo-output", "pvt"], ["--oppo-compatible", ""]] {
                let mut args = vec![
                    "xdremux",
                    command,
                    "--input",
                    "capture.heic",
                    "--target",
                    "google",
                    conflicting[0],
                ];
                if !conflicting[1].is_empty() {
                    args.push(conflicting[1]);
                }
                assert!(Cli::try_parse_from(args).is_err());
            }
        }
        assert!(Cli::try_parse_from([
            "xdremux",
            "convert",
            "--input",
            "capture.jpg",
            "--platform",
            "android",
        ])
        .is_err());
    }

    #[test]
    fn target_still_naming_does_not_replace_a_source_or_existing_output() {
        let root = unique_dir("target-still");
        fs::create_dir_all(&root).unwrap();
        let input = root.join("capture.heic");
        fs::write(&input, b"original").unwrap();
        let first = default_target_still_output(&input);
        assert_eq!(first, root.join("capture.xdremux.heic"));
        fs::write(&first, b"previous").unwrap();
        assert_eq!(
            default_target_still_output(&input),
            root.join("capture.xdremux (2).heic")
        );
        assert_eq!(fs::read(input).unwrap(), b"original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hdr_profile_is_carried_by_convert_and_batch_and_conflicts_with_editing() {
        for command in ["convert", "batch"] {
            let cli = parse(&[
                command,
                "--input",
                "capture.heic",
                "--hdr-profile",
                "bt2020-pq",
            ]);
            let product = match cli.command {
                RootCommand::Convert(args) => args.product,
                RootCommand::Batch(args) => args.product,
                _ => unreachable!(),
            };
            assert_eq!(product.request().hdr_profile, HdrExportProfile::Bt2020Pq);
            for other in [
                "--oppo-compatible",
                "--apple-styles",
                "--apple-portrait",
                "--apple-cinematic",
            ] {
                assert!(Cli::try_parse_from([
                    "xdremux",
                    command,
                    "--input",
                    "capture.heic",
                    "--hdr-profile",
                    "bt2020-hlg",
                    other
                ])
                .is_err());
            }
        }
    }

    #[test]
    fn convert_accepts_oppo_native_portrait_profile() {
        let command = parse(&[
            "convert",
            "--input",
            "portrait.heic",
            "--apple-portrait-oppo",
        ]);
        let RootCommand::Convert(arguments) = command.command else {
            panic!("expected convert command");
        };
        assert!(arguments.product.apple_portrait_oppo);
        assert_eq!(
            arguments.product.portrait_profile(),
            ApplePortraitSemanticProfile::OppoNative
        );
        assert!(arguments.product.request().apple_features.portrait);
    }

    #[test]
    fn convert_rejects_combining_complete_and_oppo_native_portrait() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_from(
                [
                    "convert",
                    "--input",
                    "portrait.heic",
                    "--apple-portrait",
                    "--apple-portrait-oppo",
                ],
                &mut stdout,
                &mut stderr,
            ),
            2
        );
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("cannot be used with"));
    }

    #[test]
    fn convert_accepts_explicit_output() {
        let command = parse(&[
            "convert",
            "--input",
            "capture.heic",
            "--output",
            "converted.heic",
        ]);
        let RootCommand::Convert(arguments) = command.command else {
            panic!("expected convert command");
        };
        assert_eq!(arguments.input, PathBuf::from("capture.heic"));
        assert_eq!(arguments.output, Some(PathBuf::from("converted.heic")));
    }

    #[test]
    fn convert_requires_named_input() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(["convert"], &mut stdout, &mut stderr), 2);
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("--input <INPUT>"));
    }

    #[test]
    fn batch_rejects_zero_jobs_as_usage_error() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_from(
                ["batch", "--input", "capture.heic", "--jobs", "0"],
                &mut stdout,
                &mut stderr,
            ),
            2
        );
        assert!(stdout.is_empty());
        let error = String::from_utf8(stderr).unwrap();
        assert!(
            error.contains("--jobs must be greater than zero"),
            "{error}"
        );
    }

    #[test]
    fn batch_requires_a_source() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(["batch"], &mut stdout, &mut stderr), 2);
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("at least one --input or --input-dir"));
    }

    #[test]
    fn batch_accepts_repeatable_inputs() {
        let command = parse(&[
            "batch",
            "--input",
            "a.heic",
            "--input",
            "b.jpg",
            "--output-dir",
            "out",
        ]);
        let RootCommand::Batch(arguments) = command.command else {
            panic!("expected batch command");
        };
        assert_eq!(
            arguments.inputs,
            vec![PathBuf::from("a.heic"), PathBuf::from("b.jpg")]
        );
        assert_eq!(arguments.output_dir, Some(PathBuf::from("out")));
        assert!(!arguments.skip_existing);
        assert!(!arguments.resume);
        assert_eq!(arguments.checkpoint, None);
        assert!(!arguments.categorize);
        assert!(!arguments.product.oppo_compatible);
        assert!(!arguments.product.apple_portrait);
        assert!(!arguments.product.apple_portrait_oppo);
        assert!(arguments.jobs >= 1 && arguments.jobs <= 4);
    }

    #[test]
    fn batch_accepts_oppo_gallery_product_intent() {
        let command = parse(&["batch", "--input", "a.heic", "--oppo-compatible"]);
        let RootCommand::Batch(arguments) = command.command else {
            panic!("expected batch command");
        };
        assert!(arguments.product.oppo_compatible);
        assert!(arguments
            .product
            .request()
            .requests_oppo_gallery_compatibility());
    }

    #[test]
    fn conversion_accepts_apple_portrait_product_intent() {
        for command in ["convert", "batch"] {
            let arguments = vec![command, "--input", "capture.heic", "--apple-portrait"];
            let parsed = parse(&arguments);
            match parsed.command {
                RootCommand::Convert(arguments) => {
                    assert!(arguments.product.apple_portrait);
                    assert!(arguments.product.request().apple_features.portrait);
                    assert!(!arguments
                        .product
                        .request()
                        .requests_oppo_gallery_compatibility());
                }
                RootCommand::Batch(arguments) => {
                    assert!(arguments.product.apple_portrait);
                    assert!(arguments.product.request().apple_features.portrait);
                    assert!(!arguments
                        .product
                        .request()
                        .requests_oppo_gallery_compatibility());
                }
                _ => panic!("expected {command} command"),
            }
        }
    }

    #[test]
    fn apple_portrait_and_oppo_compatibility_are_incompatible_usage() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_from(
                [
                    "convert",
                    "--input",
                    "capture.heic",
                    "--apple-portrait",
                    "--oppo-compatible",
                ],
                &mut stdout,
                &mut stderr,
            ),
            2
        );
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("cannot be used with"));
    }

    #[test]
    fn batch_discovery_is_non_recursive_by_default_and_recursive_on_request() {
        let root = unique_dir("discovery");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("A.HEIC"), b"a").unwrap();
        fs::write(root.join("ignore.txt"), b"x").unwrap();
        fs::write(root.join(".hidden.heic"), b"x").unwrap();
        fs::write(root.join("old.xdremux.heic"), b"x").unwrap();
        fs::write(root.join("old.xdremux (2).heic"), b"x").unwrap();
        fs::write(nested.join("B.jpg"), b"b").unwrap();

        let flat = BatchArgs {
            inputs: Vec::new(),
            input_dirs: vec![root.clone()],
            recursive: false,
            output_dir: None,
            target: None,
            motion_target: None,
            motion_video_compat: None,
            accept_unverified_target: false,
            skip_existing: false,
            resume: false,
            checkpoint: None,
            categorize: false,
            product: ProductConversionArgs::default(),
            jobs: 1,
            json: false,
        };
        assert_eq!(
            discover_batch_inputs(&flat).unwrap(),
            vec![root.join("A.HEIC")]
        );

        let recursive = BatchArgs {
            recursive: true,
            ..flat
        };
        assert_eq!(
            discover_batch_inputs(&recursive).unwrap(),
            vec![root.join("A.HEIC"), nested.join("B.jpg")]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn batch_output_planning_is_source_safe_and_reserves_live_photo_companions() {
        let root = unique_dir("planning");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("capture.heic");
        let b = root.join("capture.jpg");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        let plan = plan_batch_items(
            &[a.clone(), b.clone()],
            &BatchPlanOptions {
                output_dir: Some(root.clone()),
                ..BatchPlanOptions::default()
            },
        )
        .unwrap();
        assert_eq!(plan.len(), 2);
        assert_ne!(plan[0].output, a);
        assert_ne!(plan[1].output, b);
        assert_ne!(plan[0].output, plan[1].output);
        assert_ne!(
            plan[0].output.with_extension("mov"),
            plan[1].output.with_extension("mov")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn batch_failure_human_name_does_not_leak_workspace_paths() {
        assert_eq!(
            human_batch_name(Path::new("/temporary/workspace/bad.heic")),
            "bad.heic"
        );
        assert_eq!(human_batch_name(Path::new("bad.heic")), "bad.heic");
    }

    #[test]
    fn help_and_version_are_successful_control_flow() {
        for arguments in [["--help"], ["--version"]] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            assert_eq!(run_from(arguments, &mut stdout, &mut stderr), 0);
            assert!(!stdout.is_empty());
            assert!(stderr.is_empty());
        }
    }

    #[test]
    fn unknown_command_is_a_usage_error() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(["frobnicate"], &mut stdout, &mut stderr), 2);
        assert!(stdout.is_empty());
        assert!(String::from_utf8(stderr).unwrap().contains("frobnicate"));
    }

    #[test]
    fn conversion_help_exposes_intent_not_internal_policy() {
        for command in ["convert", "batch"] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            assert_eq!(run_from([command, "--help"], &mut stdout, &mut stderr), 0);
            assert!(stderr.is_empty());
            let help = String::from_utf8(stdout).unwrap();
            assert!(help.contains("--oppo-compatible"), "{help}");
            assert!(help.contains("--apple-portrait"), "{help}");
            for internal in [
                "--family",
                "--oppo-compat ",
                "--oppo-camera-tail",
                "--input-processing",
                "--tmap-format",
            ] {
                assert!(
                    !help.contains(internal),
                    "internal option {internal} leaked into {command} help:
{help}"
                );
            }
        }
    }

    #[test]
    fn cinematic_defaults_to_automatic_camera_on_both_entry_points() {
        for command in ["convert", "batch"] {
            let cli = parse(&[command, "--input", "clip.mov", "--apple-cinematic"]);
            let options = match cli.command {
                RootCommand::Convert(args) => args.cinematic_options(),
                RootCommand::Batch(args) => args.product.cinematic_options(),
                _ => panic!("conversion expected"),
            };
            assert_eq!(
                options.focal_length,
                xdremux_runtime::CinematicFocalLength::Automatic
            );
        }
    }

    #[test]
    fn camera_estimate_is_convert_only_and_manual_focal_has_priority() {
        let arguments = [
            "convert",
            "--input",
            "clip.mp4",
            "--apple-cinematic",
            "--cinematic-camera-estimate",
            "camera.json",
        ];
        let cli = parse(&arguments);
        let RootCommand::Convert(convert) = cli.command else {
            panic!("convert expected")
        };
        assert_eq!(
            convert.cinematic_options().focal_length,
            xdremux_runtime::CinematicFocalLength::CameraEstimate(PathBuf::from("camera.json"))
        );
        let cli = parse(&[arguments.as_slice(), &["--focal-length-35mm", "50"]].concat());
        let RootCommand::Convert(convert) = cli.command else {
            panic!("convert expected")
        };
        assert_eq!(
            convert.cinematic_options().focal_length,
            xdremux_runtime::CinematicFocalLength::Assumed(50.0)
        );
        for args in [
            vec![
                "convert",
                "--input",
                "clip.mp4",
                "--cinematic-camera-estimate",
                "camera.json",
            ],
            vec![
                "batch",
                "--input",
                "clip.mp4",
                "--apple-cinematic",
                "--cinematic-camera-estimate",
                "camera.json",
            ],
        ] {
            assert!(parse_cli(args.into_iter().map(OsString::from)).is_err());
        }
    }

    #[test]
    fn cinematic_requests_and_video_discovery_follow_the_selected_intent() {
        for command in ["convert", "batch"] {
            let cli = parse(&[
                command,
                "--input",
                "clip.mp4",
                "--apple-cinematic",
                "--focal-length-35mm",
                "35",
                "--aperture",
                "4",
            ]);
            let product = match &cli.command {
                RootCommand::Convert(a) => &a.product,
                RootCommand::Batch(a) => &a.product,
                _ => panic!("conversion expected"),
            };
            assert!(product.request().apple_features.cinematic);
            assert_eq!(
                product.cinematic_options().focal_length,
                xdremux_runtime::CinematicFocalLength::Assumed(35.0)
            );
            assert_eq!(product.cinematic_options().aperture, 4.0);
        }
        let root = unique_dir("cinematic-discovery");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("clip.MOV"), b"video").unwrap();
        fs::write(root.join("capture.JPG"), b"image").unwrap();
        fs::write(root.join("clip.xdremux.mov"), b"generated").unwrap();
        let product = ProductConversionArgs {
            apple_cinematic: true,
            ..ProductConversionArgs::default()
        };
        let mut found = Vec::new();
        discover_directory(&root, false, true, &mut found).unwrap();
        assert_eq!(found, vec![root.join("clip.MOV")]);
        found.clear();
        discover_directory(&root, false, false, &mut found).unwrap();
        assert_eq!(found, vec![root.join("capture.JPG")]);
        let options = BatchPlanOptions {
            output_dir: Some(root.join("out")),
            cinematic_output: product.request().apple_features.cinematic,
            ..BatchPlanOptions::default()
        };
        let planned =
            plan_batch_items(&[root.join("clip.MOV"), root.join("clip.mp4")], &options).unwrap();
        assert_eq!(planned[0].output, root.join("out/clip.xdremux.mov"));
        assert_eq!(planned[1].output, root.join("out/clip.xdremux (2).mov"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn clap_command_definition_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn cli_outcome_maps_to_expected_exit_codes() {
        assert_eq!(CliOutcome::Success.exit_code(), 0);
        assert_eq!(CliOutcome::Failure.exit_code(), 1);
        assert_eq!(CliOutcome::Usage.exit_code(), 2);
        assert_eq!(CliOutcome::from_success(true), CliOutcome::Success);
        assert_eq!(CliOutcome::from_success(false), CliOutcome::Failure);
    }

    #[test]
    fn portable_inference_flags_and_models_subcommand_parse_cleanly() {
        let cli = parse(&[
            "convert",
            "--input",
            "photo.jpg",
            "--apple-portrait",
            "--inference-backend",
            "portable",
            "--models-dir",
            "models-dir",
            "--model-profile",
            "high-quality",
            "--allow-research-models",
            "--focus-point",
            "0.4,0.6",
            "--portrait-aperture",
            "2.0",
        ]);
        let RootCommand::Convert(args) = cli.command else {
            panic!("expected convert");
        };
        assert_eq!(
            args.product.inference_backend,
            InferenceBackendPreference::Portable
        );
        assert_eq!(
            args.product.model_profile,
            PortableModelProfile::HighQuality
        );
        assert!(args.product.allow_research_models);
        assert_eq!(args.product.focus_point, Some((0.4, 0.6)));
        assert_eq!(args.product.portrait_aperture, Some(2.0));
        assert!(args.product.should_use_portable_for_proxdr().unwrap());

        // Reject out-of-range focus-point and portrait-aperture
        assert!(Cli::try_parse_from([
            "xdremux",
            "convert",
            "--input",
            "photo.jpg",
            "--apple-portrait",
            "--focus-point",
            "1.5,0.5",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "xdremux",
            "convert",
            "--input",
            "photo.jpg",
            "--apple-portrait",
            "--portrait-aperture",
            "0.5",
        ])
        .is_err());

        // Models list against a temporary manifest reports research_only accurately
        let dir = unique_dir("models-list");
        fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema_version": 1,
            "profiles": {
                "standard": {
                    "depth": {
                        "kind": "depth_pro_2",
                        "path": "depth_pro_2.onnx",
                        "sha256": "0".repeat(64),
                        "license": "Apple ML Research (non-commercial research only)",
                        "research_only": true
                    }
                }
            }
        });
        fs::write(
            dir.join("models.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let status = run_from(
            [
                "models",
                "list",
                "--models-dir",
                dir.to_str().unwrap(),
                "--json",
            ],
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(status, 0, "{}", String::from_utf8_lossy(&stderr));
        let doc: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(doc["command"], "models-list");
        assert_eq!(doc["models"][0]["research_only"], true);
        assert_eq!(doc["models"][0]["allowed"], false);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dng_styles_texture_backend_flags_parse_and_route_cleanly() {
        let default_cli = parse(&["dng-styles", "--input", "photo.dng", "--output", "out.heic"]);
        let RootCommand::DngStyles(default_args) = default_cli.command else {
            panic!("expected dng-styles");
        };
        assert_eq!(
            default_args.inference_backend,
            InferenceBackendPreference::Auto
        );
        assert_eq!(default_args.model_profile, PortableModelProfile::Standard);
        assert!(!default_args.allow_research_models);
        assert!(!default_args.uses_portable_texture());

        let portable_cli = parse(&[
            "dng-styles",
            "--input",
            "photo.dng",
            "--output",
            "out.heic",
            "--inference-backend",
            "portable",
            "--models-dir",
            "models-dir",
            "--model-profile",
            "high-quality",
            "--allow-research-models",
        ]);
        let RootCommand::DngStyles(portable_args) = portable_cli.command else {
            panic!("expected dng-styles");
        };
        assert_eq!(
            portable_args.inference_backend,
            InferenceBackendPreference::Portable
        );
        assert_eq!(
            portable_args.model_profile,
            PortableModelProfile::HighQuality
        );
        assert!(portable_args.allow_research_models);
        assert!(portable_args.uses_portable_texture());

        let auto_override_cli = parse(&[
            "dng-styles",
            "--input",
            "photo.dng",
            "--output",
            "out.heic",
            "--models-dir",
            "models-dir",
        ]);
        let RootCommand::DngStyles(auto_override) = auto_override_cli.command else {
            panic!("expected dng-styles");
        };
        assert!(auto_override.uses_portable_texture());

        let apple_cli = parse(&[
            "dng-styles",
            "--input",
            "photo.dng",
            "--output",
            "out.heic",
            "--inference-backend",
            "apple",
            "--models-dir",
            "models-dir",
        ]);
        let RootCommand::DngStyles(apple_args) = apple_cli.command else {
            panic!("expected dng-styles");
        };
        assert!(!apple_args.uses_portable_texture());
    }
}
