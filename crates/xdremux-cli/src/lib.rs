#![forbid(unsafe_code)]

mod categorize;
mod hdr_look;
mod i18n;
mod live_style_bench;
mod models;
mod reconstruct_styles;
mod validate;

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::{error::ErrorKind, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use i18n::{message, Language};
use serde_json::json;
use xdremux_engine::{
    explicit_jpeg_preflight, target_preflight, AppleFeatureRequest, ConversionRequest,
    ConversionTarget, InferenceBackendPreference, LivePhotoOutput, MotionOutputTarget,
    MotionVideoCompatibility, PortableModelProfile, TargetAssetKind, TargetPreflight,
};
use xdremux_runtime::{
    is_harmony_motion_photo, motion_photo_checkpoint_path, plan_batch_items,
    resolve_motion_output_target, AndroidMotionPhotoFileReceipt, ApplePortraitSemanticProfile,
    BatchAssetKind, BatchExecutionOptions, BatchPlanOptions, BatchSuccessDisposition,
    PortableInferConfig, PortablePortraitOptions, PortableRuntime, PortableStylesOptions,
    VendorMetadataCarry,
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
    about = "Convert, organize, and render HDR look for ProXDR, Motion Photo, and Styles assets.",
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
    /// Convert one or more supported files or directories.
    Convert(ConvertArgs),
    /// Render HDR stills and Live Photos with De-LTM or the original look.
    HdrLook(hdr_look::HdrLookArgs),
    /// Classify photo assets and publish them into deterministic folders.
    Categorize(categorize::CategorizeArgs),
    /// List or verify local portable ONNX models for cross-platform Portrait and Styles inference.
    Models(models::ModelsArgs),
}

#[derive(Debug, Parser)]
#[command(
    name = "xdremux-dev",
    version,
    about = "Internal development, validation, and research diagnostics for XDRemux.",
    disable_help_subcommand = true
)]
struct DevCli {
    /// Human-readable language (en or zh-CN); JSON is never translated.
    #[arg(long, global = true, value_name = "LANG", value_parser = Language::parse)]
    lang: Option<Language>,
    #[command(subcommand)]
    command: DevCommand,
}

#[derive(Debug, Subcommand)]
enum DevCommand {
    /// Inspect one input without converting it.
    Inspect(InspectArgs),
    /// Validate one canonical output without converting it.
    Validate(validate::ValidateArgs),
    /// Reconstruct relative scene HDR using a photo's embedded Photographic Styles resources (macOS).
    ReconstructStyles(reconstruct_styles::ReconstructStylesArgs),
    /// Strip, splice, or inspect Live Photo Photographic Styles resources for paired benchmarks.
    LiveStyleBench(live_style_bench::LiveStyleBenchArgs),
}

#[derive(Debug)]
struct CinematicEnvelopeArgs {
    input: PathBuf,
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

fn parse_apply_style_cast(raw: &str) -> Result<xdremux_engine::AppleLiveStyleCast, String> {
    xdremux_engine::AppleLiveStyleCast::parse(raw).map_err(|_| {
        format!(
            "unsupported --apply-style cast '{raw}'; expected one of: standard, amber, gold, rose-gold, neutral, cool-rose, vibrant, natural, luminous, dramatic, quiet, cozy, ethereal, muted-bw, stark-bw"
        )
    })
}

fn parse_style_bias(raw: &str) -> Result<f32, String> {
    let value: f32 = raw
        .trim()
        .parse()
        .map_err(|e| format!("invalid style parameter '{raw}': {e}"))?;
    if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
        return Err("style tone/color must be finite and within [-1.0, 1.0]".to_owned());
    }
    Ok(value)
}

fn parse_style_intensity(raw: &str) -> Result<f32, String> {
    let value: f32 = raw
        .trim()
        .parse()
        .map_err(|e| format!("invalid --style-intensity '{raw}': {e}"))?;
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err("--style-intensity must be finite and within [0.0, 1.0]".to_owned());
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub(crate) enum MotionFormat {
    /// Apple Live Photo HEIC + MOV file pair.
    Pair,
    /// Apple Live Photo PVT directory bundle.
    Pvt,
    /// Single-file Google Motion Photo JPEG.
    Jpeg,
    /// Single-file Google Motion Photo HEIC.
    Heic,
}

impl MotionFormat {
    const fn to_motion_target(self) -> MotionOutputTarget {
        match self {
            Self::Pair => MotionOutputTarget::ApplePair,
            Self::Pvt => MotionOutputTarget::ApplePvt,
            Self::Jpeg => MotionOutputTarget::GoogleJpeg,
            Self::Heic => MotionOutputTarget::GoogleHeic,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub(crate) enum AppleFeature {
    /// Generate or preserve the complete Apple Portrait editing resource set (cross-platform).
    Portrait,
    /// Use captured OPPO depth and masks without Vision (single files with portable).
    PortraitOppo,
    /// Generate Photographic Styles and Texture Styles for HDR stills (cross-platform), DNGs, and Live Photos (macOS 27).
    Styles,
    /// Create a pending Cinematic MOV (portable center AF or macOS 27).
    Cinematic,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AppleSelection {
    portrait: bool,
    portrait_oppo: bool,
    styles: bool,
    cinematic: bool,
}

impl AppleSelection {
    fn from_features(features: &[AppleFeature]) -> Result<Self, &'static str> {
        let unique = features.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() > 1 {
            if unique.contains(&AppleFeature::Portrait)
                && unique.contains(&AppleFeature::PortraitOppo)
            {
                return Err("cannot combine portrait and portrait-oppo");
            }
            return Err(
                "combining multiple Apple editing features in one conversion is not yet supported",
            );
        }
        let mut selection = Self::default();
        if let Some(feature) = unique.into_iter().next() {
            match feature {
                AppleFeature::Portrait => selection.portrait = true,
                AppleFeature::PortraitOppo => selection.portrait_oppo = true,
                AppleFeature::Styles => selection.styles = true,
                AppleFeature::Cinematic => selection.cinematic = true,
            }
        }
        Ok(selection)
    }

    const fn any(self) -> bool {
        self.portrait || self.portrait_oppo || self.styles || self.cinematic
    }

    const fn portrait_any(self) -> bool {
        self.portrait || self.portrait_oppo
    }

    const fn portrait_profile(self) -> ApplePortraitSemanticProfile {
        if self.portrait_oppo {
            ApplePortraitSemanticProfile::OppoNative
        } else {
            ApplePortraitSemanticProfile::Complete
        }
    }

    fn request(self, live_photo_output: LivePhotoOutput) -> ConversionRequest {
        let mut request = if self.portrait_any() {
            ConversionRequest {
                apple_features: AppleFeatureRequest {
                    portrait: true,
                    ..AppleFeatureRequest::default()
                },
                ..ConversionRequest::default()
            }
        } else if self.cinematic {
            ConversionRequest {
                apple_features: AppleFeatureRequest {
                    cinematic: true,
                    ..AppleFeatureRequest::default()
                },
                ..ConversionRequest::default()
            }
        } else if self.styles {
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
        request.live_photo_output = live_photo_output;
        request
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
struct ConvertArgs {
    /// Input files or directories.
    #[arg(required = true, value_name = "INPUT")]
    inputs: Vec<PathBuf>,
    /// Output file (single input) or output directory.
    ///
    /// When omitted, each output is written beside its source without overwriting it.
    #[arg(short = 'o', long, value_name = "PATH", conflicts_with = "in_place")]
    output: Option<PathBuf>,
    /// Replace ProXDR still inputs in place (stills only).
    #[arg(long, conflicts_with_all = ["output", "categorize", "resume"])]
    in_place: bool,
    /// Recurse into input directories. Symlinks are never followed.
    #[arg(short = 'r', long)]
    recursive: bool,
    /// Destination platform or vendor preset (default: apple).
    #[arg(long, value_name = "TARGET")]
    target: Option<ConversionTarget>,
    /// Explicit Motion Photo package or container override: pair, pvt, jpeg, or heic.
    #[arg(long, value_enum, value_name = "FORMAT")]
    motion_format: Option<MotionFormat>,
    /// Apple editing features (comma-separated: portrait, portrait-oppo, styles, cinematic).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "FEATURES")]
    apple: Vec<AppleFeature>,
    /// Inference backend for Portrait/Styles: auto (default), portable (ONNX), or apple (macOS).
    #[arg(
        long,
        default_value = "auto",
        value_name = "auto|portable|apple",
        value_parser = parse_inference_backend
    )]
    inference_backend: InferenceBackendPreference,
    /// Directory containing models.json and ONNX weights for portable inference.
    #[arg(long, value_name = "DIR")]
    models_dir: Option<PathBuf>,
    /// Portable ONNX model profile: standard (default) or high-quality.
    #[arg(
        long,
        default_value = "standard",
        value_name = "standard|high-quality",
        value_parser = models::parse_profile
    )]
    model_profile: PortableModelProfile,
    /// Explicitly allow user-supplied research-only model weights (such as Depth Pro 2).
    #[arg(long)]
    allow_research_models: bool,
    /// Explicit normalized focus point X,Y in [0,1] for portable Portrait conversion.
    #[arg(long, value_name = "X,Y", value_parser = parse_focus_point)]
    focus_point: Option<(f64, f64)>,
    /// Simulated Portrait aperture f-number in [1.0, 32.0] for portable Portrait conversion.
    #[arg(long, value_name = "F", value_parser = parse_portrait_aperture)]
    portrait_aperture: Option<f64>,
    /// Experimental Mode B for one Motion Photo. Re-encode primary video and attach Key 1 and StyleDeltaMap.
    #[arg(long, value_name = "CAST", value_parser = parse_apply_style_cast)]
    apply_style: Option<xdremux_engine::AppleLiveStyleCast>,
    /// Opt-in Mode B Live Photo Photographic Style tone bias in [-1.0, 1.0] (default: 0.0).
    #[arg(long, allow_hyphen_values = true, value_name = "TONE", value_parser = parse_style_bias)]
    style_tone: Option<f32>,
    /// Opt-in Mode B Live Photo Photographic Style color bias in [-1.0, 1.0] (default: 0.0).
    #[arg(long, allow_hyphen_values = true, value_name = "COLOR", value_parser = parse_style_bias)]
    style_color: Option<f32>,
    /// Opt-in Mode B Live Photo Photographic Style intensity in [0.0, 1.0] (default: 1.0).
    #[arg(long, value_name = "INTENSITY", value_parser = parse_style_intensity)]
    style_intensity: Option<f32>,
    /// Override recorded/automatically estimated Cinematic 35mm-equivalent focal length.
    #[arg(long, value_name = "MM")]
    focal_length_35mm: Option<f32>,
    /// Assumed capture aperture for Cinematic rendering metadata.
    #[arg(long, value_name = "F")]
    aperture: Option<f32>,
    /// Maximum number of concurrent conversions; must be greater than zero.
    #[arg(
        short = 'j',
        long,
        default_value_t = default_batch_jobs(),
        value_name = "N",
        value_parser = parse_batch_jobs
    )]
    jobs: usize,
    /// Resume completed Motion Photo work from the output directory checkpoint and retry remaining items.
    #[arg(long)]
    resume: bool,
    /// File converted assets by asset type and primary capture mode.
    #[arg(long)]
    categorize: bool,
    /// Confirm unverified target warnings in non-interactive runs.
    #[arg(short = 'y', long)]
    yes: bool,
    /// Emit one machine-readable JSON receipt instead of human progress.
    #[arg(long)]
    json: bool,
}

impl ConvertArgs {
    fn live_apply_style_params(&self) -> Option<xdremux_engine::AppleLiveStyleApplyParams> {
        if self.apply_style.is_none()
            && self.style_tone.is_none()
            && self.style_color.is_none()
            && self.style_intensity.is_none()
        {
            return None;
        }
        Some(xdremux_engine::AppleLiveStyleApplyParams {
            cast: self
                .apply_style
                .unwrap_or(xdremux_engine::AppleLiveStyleCast::Standard),
            tone: self.style_tone.unwrap_or(0.0),
            color: self.style_color.unwrap_or(0.0),
            intensity: self.style_intensity.unwrap_or(1.0),
        })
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

    fn explicit_motion_target(&self) -> Option<MotionOutputTarget> {
        self.motion_format.map(MotionFormat::to_motion_target)
    }

    fn selected_motion_target(&self) -> Option<MotionOutputTarget> {
        self.explicit_motion_target()
            .or_else(|| self.target.and_then(|target| target.capabilities().motion))
    }

    fn live_photo_output(&self) -> LivePhotoOutput {
        match self.motion_format {
            Some(MotionFormat::Pvt) => LivePhotoOutput::Pvt,
            _ => LivePhotoOutput::Pair,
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

    fn uses_portable_dng_texture(&self) -> bool {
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

    fn should_use_portable_for_proxdr(&self, apple: AppleSelection) -> Result<bool, String> {
        if apple.portrait_oppo {
            #[cfg(target_os = "macos")]
            return Ok(false);
            #[cfg(not(target_os = "macos"))]
            return Err("--apple portrait-oppo requires macOS ImageIO/Core Image".to_owned());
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

fn is_dng_input(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dng"))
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

fn parse_dev_cli_language(
    args: impl IntoIterator<Item = OsString>,
    language: Language,
) -> Result<DevCli, clap::Error> {
    let matches = i18n::command(DevCli::command(), language)
        .try_get_matches_from(std::iter::once(OsString::from("xdremux-dev")).chain(args))?;
    DevCli::from_arg_matches(&matches)
}

#[cfg(test)]
fn parse_cli(args: impl IntoIterator<Item = OsString>) -> Result<Cli, clap::Error> {
    parse_cli_language(args, Language::En)
}

#[cfg(test)]
fn parse_dev_cli(args: impl IntoIterator<Item = OsString>) -> Result<DevCli, clap::Error> {
    parse_dev_cli_language(args, Language::En)
}

fn write_command_help(
    command: clap::Command,
    language: Language,
    stdout: &mut impl Write,
) -> CliOutcome {
    let mut command = i18n::command(command, language);
    match command
        .write_long_help(&mut *stdout)
        .and_then(|()| writeln!(stdout))
    {
        Ok(()) => CliOutcome::Success,
        Err(_) => CliOutcome::Failure,
    }
}

fn write_human_inspection(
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
        write_human_inspection(language, &inspection, stdout)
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

const CONVERT_RECEIPT_SCHEMA_VERSION: u32 = 1;

fn write_single_json_success(
    input: &Path,
    kind: &str,
    outputs: &[PathBuf],
    omitted_resource_count: Option<usize>,
    stdout: &mut impl Write,
) -> CliOutcome {
    let document = json!({
        "schema_version": CONVERT_RECEIPT_SCHEMA_VERSION,
        "command": "convert",
        "processed": 1,
        "succeeded": 1,
        "skipped_existing": 0,
        "failed": 0,
        "successes": [{
            "input": path_json(input),
            "kind": kind,
            "status": "converted",
            "outputs": outputs.iter().map(|path| path_json(path)).collect::<Vec<_>>(),
            "omitted_resource_count": omitted_resource_count,
        }],
        "failures": [],
    });
    CliOutcome::from_success(
        serde_json::to_writer_pretty(&mut *stdout, &document).is_ok() && writeln!(stdout).is_ok(),
    )
}

fn write_single_json_failure(
    input: &Path,
    output: Option<&Path>,
    error: &str,
    stdout: &mut impl Write,
) -> CliOutcome {
    let document = json!({
        "schema_version": CONVERT_RECEIPT_SCHEMA_VERSION,
        "command": "convert",
        "processed": 1,
        "succeeded": 0,
        "skipped_existing": 0,
        "failed": 1,
        "successes": [],
        "failures": [{
            "input": path_json(input),
            "output": output.map(path_json).unwrap_or_default(),
            "error": error,
            "published_outputs": [],
            "published_unrecorded": false,
        }],
    });
    let _ = serde_json::to_writer_pretty(&mut *stdout, &document)
        .map_err(io::Error::other)
        .and_then(|()| writeln!(stdout));
    CliOutcome::Failure
}

fn report_single_failure(
    language: Language,
    json_output: bool,
    input: &Path,
    output: Option<&Path>,
    error: impl AsRef<str>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let error = error.as_ref();
    if json_output {
        write_single_json_failure(input, output, error, stdout)
    } else {
        let _ = writeln!(
            stderr,
            "{}",
            message!(language, "error: {error}", "错误：{error}")
        );
        CliOutcome::Failure
    }
}

/// Select the output container from the requested file extension.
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

fn is_output_directory_hint(path: &Path) -> bool {
    if path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("pvt"))
    {
        return false;
    }
    if path.is_dir() {
        return true;
    }
    let raw = path.to_string_lossy();
    if raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR) {
        return true;
    }
    !path.exists() && path.extension().is_none()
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

fn default_still_output(input: &Path) -> PathBuf {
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
    receipt: AndroidMotionPhotoFileReceipt,
    json_output: bool,
    stdout: &mut impl Write,
) -> CliOutcome {
    if json_output {
        return write_single_json_success(
            input,
            "motion-photo",
            std::slice::from_ref(&receipt.output),
            Some(receipt.omitted_resource_count),
            stdout,
        );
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
    CliOutcome::from_success(
        writeln!(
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
        .is_ok(),
    )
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
            "stopped before writing. Re-run with -y/--yes to accept this risk in a non-interactive session. That option does not enable a missing encoder",
            "写入前已停止。非交互运行需要 -y/--yes 才接受此风险。该选项不能启用尚不存在的编码器"
        )
    );
    CliOutcome::Failure
}

fn convert_iso_heif(
    language: Language,
    source: &[u8],
    paths: (&Path, &Path),
    request: ConversionRequest,
    json_output: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let (input, output) = paths;
    let request = ConversionRequest {
        container: container_for_output(output),
        ..request
    };
    let runtime = PortableRuntime::new();
    let receipt = match runtime.convert_iso_heif_file(source, output, request, |_| {}) {
        Ok(receipt) => receipt,
        Err(error) => {
            return report_single_failure(
                language,
                json_output,
                input,
                Some(output),
                error.to_string(),
                stdout,
                stderr,
            );
        }
    };
    if json_output {
        return write_single_json_success(
            input,
            "pro-xdr",
            std::slice::from_ref(&output.to_path_buf()),
            None,
            stdout,
        );
    }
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

fn run_dng_styles_convert(
    language: Language,
    input: &Path,
    output: &Path,
    arguments: &ConvertArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    #[cfg(target_os = "macos")]
    let result = {
        let options = if arguments.uses_portable_dng_texture() {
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
                    input,
                    output,
                    &options,
                )
                .map_err(|error| error.to_string())
            })
        })
    };
    #[cfg(not(target_os = "macos"))]
    let result: Result<(), String> = {
        let _ = (input, output, arguments.uses_portable_dng_texture());
        Err("DNG Styles requires the macOS Apple adapter".into())
    };
    match result {
        Ok(()) => {
            if arguments.json {
                return write_single_json_success(
                    input,
                    "dng-styles",
                    std::slice::from_ref(&output.to_path_buf()),
                    None,
                    stdout,
                );
            }
            CliOutcome::from_success(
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
                .is_ok(),
            )
        }
        Err(error) => report_single_failure(
            language,
            arguments.json,
            input,
            Some(output),
            error,
            stdout,
            stderr,
        ),
    }
}

fn report_model_free_conversion(
    language: Language,
    json: bool,
    paths: (&Path, &Path),
    kind: &str,
    result: Result<PathBuf, xdremux_runtime::RuntimeError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let (input, output) = paths;
    match result {
        Ok(path) if json => write_single_json_success(input, kind, &[path], None, stdout),
        Ok(path) => CliOutcome::from_success(
            writeln!(
                stdout,
                "{}",
                message!(
                    language,
                    "created: {} (backend=portable evidence=portable-structural)",
                    "已创建：{}（后端=portable 证据=portable-structural）",
                    path.display()
                )
            )
            .is_ok(),
        ),
        Err(e) => report_single_failure(
            language,
            json,
            input,
            Some(output),
            e.to_string(),
            stdout,
            stderr,
        ),
    }
}

fn run_portable_portrait_convert(
    language: Language,
    runtime: &PortableRuntime,
    source: &[u8],
    paths: (&Path, &Path),
    arguments: &ConvertArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let (input, output) = paths;
    if arguments.allow_research_models {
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
        arguments.models_dir.as_deref(),
        arguments.model_profile,
        arguments.allow_research_models,
    ) {
        Ok(cfg) => cfg,
        Err(error) => {
            return report_single_failure(
                language,
                arguments.json,
                input,
                Some(output),
                error.to_string(),
                stdout,
                stderr,
            );
        }
    };
    let options = PortablePortraitOptions {
        infer,
        focus_point: arguments.focus_point,
        simulated_aperture: arguments.portrait_aperture,
    };
    match runtime.convert_portable_portrait_file(source, output, &options) {
        Ok(receipt) => {
            if arguments.json {
                return write_single_json_success(
                    input,
                    "pro-xdr",
                    std::slice::from_ref(&receipt.output),
                    None,
                    stdout,
                );
            }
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
        Err(error) => report_single_failure(
            language,
            arguments.json,
            input,
            Some(output),
            error.to_string(),
            stdout,
            stderr,
        ),
    }
}

fn run_portable_styles_convert(
    language: Language,
    runtime: &PortableRuntime,
    source: &[u8],
    paths: (&Path, &Path),
    arguments: &ConvertArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let (input, output) = paths;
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
    let infer = match PortableInferConfig::discover(
        arguments.models_dir.as_deref(),
        arguments.model_profile,
        arguments.allow_research_models,
    ) {
        Ok(cfg) => cfg,
        Err(error) => {
            return report_single_failure(
                language,
                arguments.json,
                input,
                Some(output),
                error.to_string(),
                stdout,
                stderr,
            );
        }
    };
    let options = PortableStylesOptions { infer };
    match runtime.convert_portable_photographic_styles_file(source, output, &options) {
        Ok(receipt) => {
            if arguments.json {
                return write_single_json_success(
                    input,
                    "pro-xdr",
                    std::slice::from_ref(&receipt.output),
                    None,
                    stdout,
                );
            }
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
        Err(error) => report_single_failure(
            language,
            arguments.json,
            input,
            Some(output),
            error.to_string(),
            stdout,
            stderr,
        ),
    }
}

fn run_single_convert(
    language: Language,
    input: PathBuf,
    output: Option<PathBuf>,
    arguments: &ConvertArgs,
    apple: AppleSelection,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    if let Err(error) = reject_package_input(&input) {
        return report_single_failure(
            language,
            arguments.json,
            &input,
            None,
            error,
            stdout,
            stderr,
        );
    }
    if apple.cinematic {
        let options = arguments.cinematic_options();
        let output = output.unwrap_or_else(|| {
            let mut name = input.file_stem().unwrap_or_default().to_os_string();
            name.push(".xdremux.mov");
            input.with_file_name(name)
        });
        if arguments.inference_backend == InferenceBackendPreference::Portable {
            let result =
                PortableRuntime::new().generate_portable_cinematic_file(&input, &output, &options);
            return report_model_free_conversion(
                language,
                arguments.json,
                (&input, &output),
                "cinematic",
                result,
                stdout,
                stderr,
            );
        }
        return run_cinematic_envelope(
            language,
            CinematicEnvelopeArgs {
                input,
                output,
                options,
            },
            arguments.json,
            stdout,
            stderr,
        );
    }
    if apple.styles && is_dng_input(&input) {
        if arguments.in_place {
            return report_single_failure(
                language,
                arguments.json,
                &input,
                None,
                message!(
                    language,
                    "DNG Styles cannot overwrite a DNG in place; omit --in-place or specify a .heic output path",
                    "DNG 摄影风格无法原地覆盖 DNG 文件；请去掉 --in-place 或指定新的 .heic 输出路径"
                ),
                stdout,
                stderr,
            );
        }
        if arguments.motion_format.is_some() {
            return report_single_failure(
                language,
                arguments.json,
                &input,
                output.as_deref(),
                message!(
                    language,
                    "--motion-format applies only to Motion Photo inputs",
                    "--motion-format 仅适用于 Motion Photo 输入"
                ),
                stdout,
                stderr,
            );
        }
        let output = output.unwrap_or_else(|| default_still_output(&input));
        return run_dng_styles_convert(language, &input, &output, arguments, stdout, stderr);
    }

    let mut request = apple.request(arguments.live_photo_output());
    let explicit_motion_target = arguments.explicit_motion_target();
    let selected_motion_target = arguments.selected_motion_target();
    let source = match fs::read(&input) {
        Ok(value) => value,
        Err(error) => {
            let msg = message!(
                language,
                "could not read {}: {error}",
                "无法读取 {}：{error}",
                input.display()
            );
            return report_single_failure(
                language,
                arguments.json,
                &input,
                output.as_deref(),
                msg,
                stdout,
                stderr,
            );
        }
    };

    let runtime = PortableRuntime::new();
    if arguments.target == Some(ConversionTarget::Huawei)
        && explicit_motion_target.is_none()
        && is_harmony_motion_photo(&source)
    {
        if arguments.in_place {
            return report_single_failure(
                language,
                arguments.json,
                &input,
                None,
                "--in-place applies only to ProXDR/ISO still images",
                stdout,
                stderr,
            );
        }
        print_target_preflight(
            language,
            ConversionTarget::Huawei,
            target_preflight(ConversionTarget::Huawei, true, true),
            stderr,
        );
        if confirm_target(language, arguments.yes, stderr) != CliOutcome::Success {
            return CliOutcome::Failure;
        }
        let output = output.unwrap_or_else(|| {
            default_google_motion_output(&input, MotionOutputTarget::GoogleHeic)
        });
        return match runtime.convert_huawei_harmony_file(
            &source,
            &output,
            MotionVideoCompatibility::Preserve,
            arguments
                .target
                .map(VendorMetadataCarry::from_target)
                .unwrap_or_else(VendorMetadataCarry::legacy),
        ) {
            Ok(receipt) => {
                emit_android_motion_receipt(language, &input, receipt, arguments.json, stdout)
            }
            Err(error) => report_single_failure(
                language,
                arguments.json,
                &input,
                Some(&output),
                error.to_string(),
                stdout,
                stderr,
            ),
        };
    }

    let probed = probe_bytes(&source);
    if arguments.live_apply_style_params().is_some()
        && !matches!(probed, Ok(SourceAsset::MotionPhoto { .. }))
    {
        return report_single_failure(
            language,
            arguments.json,
            &input,
            output.as_deref(),
            message!(
                language,
                "active Live Photo Styles require a Motion Photo",
                "主动应用实况照片风格需要动态照片输入"
            ),
            stdout,
            stderr,
        );
    }
    let asset = match probed {
        Ok(value) => value,
        Err(error) => {
            if apple.portrait && !apple.portrait_oppo {
                if arguments.inference_backend == InferenceBackendPreference::Apple {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        output.as_deref(),
                        message!(
                            language,
                            "--inference-backend apple only supports OPPO Portrait ProXDR inputs; use --inference-backend auto or portable for ordinary still photos",
                            "--inference-backend apple 仅支持 OPPO Portrait ProXDR 输入；普通静态照片请使用 --inference-backend auto 或 portable"
                        ),
                        stdout,
                        stderr,
                    );
                }
                let out_path = if arguments.in_place {
                    input.clone()
                } else {
                    output.unwrap_or_else(|| default_still_output(&input))
                };
                return run_portable_portrait_convert(
                    language,
                    &runtime,
                    &source,
                    (&input, &out_path),
                    arguments,
                    stdout,
                    stderr,
                );
            }
            if apple.styles {
                if arguments.inference_backend == InferenceBackendPreference::Apple {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        output.as_deref(),
                        message!(
                            language,
                            "--inference-backend apple requires a ProXDR still or Motion Photo; use --inference-backend auto or portable for ISO HDR HEIC / Ultra HDR JPEG",
                            "--inference-backend apple 需要 ProXDR 静态照片或 Motion Photo；ISO HDR HEIC / Ultra HDR JPEG 请使用 --inference-backend auto 或 portable"
                        ),
                        stdout,
                        stderr,
                    );
                }
                let out_path = if arguments.in_place {
                    input.clone()
                } else {
                    output.unwrap_or_else(|| default_still_output(&input))
                };
                return run_portable_styles_convert(
                    language,
                    &runtime,
                    &source,
                    (&input, &out_path),
                    arguments,
                    stdout,
                    stderr,
                );
            }
            if xdremux_runtime::analyze_iso_heif(&source).is_ok() {
                if arguments.motion_format.is_some() {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        output.as_deref(),
                        "--motion-format applies only to Motion Photo inputs",
                        stdout,
                        stderr,
                    );
                }
                let output = if arguments.in_place {
                    input.clone()
                } else {
                    output.unwrap_or_else(|| default_still_output(&input))
                };
                return convert_iso_heif(
                    language,
                    &source,
                    (&input, &output),
                    request,
                    arguments.json,
                    stdout,
                    stderr,
                );
            }
            return report_single_failure(
                language,
                arguments.json,
                &input,
                output.as_deref(),
                error.to_string(),
                stdout,
                stderr,
            );
        }
    };

    match &asset {
        SourceAsset::MotionPhoto { .. } => {
            if arguments.in_place {
                return report_single_failure(
                    language,
                    arguments.json,
                    &input,
                    None,
                    "--in-place applies only to ProXDR/ISO still images",
                    stdout,
                    stderr,
                );
            }
            request = match target_request(arguments.target, TargetAssetKind::MotionPhoto, request)
            {
                Ok(request) => request,
                Err(error) => {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        output.as_deref(),
                        error,
                        stdout,
                        stderr,
                    );
                }
            };
            if apple.portrait_any() {
                return report_single_failure(
                    language,
                    arguments.json,
                    &input,
                    output.as_deref(),
                    message!(
                        language,
                        "Apple Portrait requires a ProXDR still",
                        "Apple Portrait 需要 ProXDR 静态照片"
                    ),
                    stdout,
                    stderr,
                );
            }
            if let Some(destination) = arguments.target {
                let heic =
                    motion_still_encoding(&source, &asset) == Some(MotionStillEncoding::Heic);
                let plan = plan_cli_motion(
                    language,
                    destination,
                    explicit_motion_target,
                    heic,
                    false,
                    stderr,
                );
                print_target_preflight(language, destination, plan, stderr);
                if confirm_target(language, arguments.yes, stderr) != CliOutcome::Success {
                    return CliOutcome::Failure;
                }
            }
            let resolved_motion_target = match selected_motion_target {
                Some(target) => match resolve_motion_output_target(target, &source, &asset) {
                    Ok(target) => Some(target),
                    Err(error) => {
                        return report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            output.as_deref(),
                            error.to_string(),
                            stdout,
                            stderr,
                        );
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
                    MotionVideoCompatibility::Preserve,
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
                        receipt,
                        arguments.json,
                        stdout,
                    ),
                    Err(error) => report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        Some(&output),
                        error.to_string(),
                        stdout,
                        stderr,
                    ),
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
            let converted = if apple.styles {
                let apply_style = arguments.live_apply_style_params();
                if arguments.inference_backend == InferenceBackendPreference::Portable {
                    match PortableInferConfig::discover(
                        arguments.models_dir.as_deref(),
                        arguments.model_profile,
                        arguments.allow_research_models,
                    ) {
                        Ok(infer) => {
                            let options = PortableStylesOptions { infer };
                            runtime.convert_portable_live_styles_file(
                                &source,
                                &input,
                                &output,
                                request,
                                &options,
                                apply_style,
                            )
                        }
                        Err(error) => {
                            return report_single_failure(
                                language,
                                arguments.json,
                                &input,
                                Some(&output),
                                error.to_string(),
                                stdout,
                                stderr,
                            );
                        }
                    }
                } else {
                    #[cfg(target_os = "macos")]
                    {
                        match resolve_apple_adapter_executable() {
                            Ok(adapter) => runtime.convert_apple_live_styles_file_with_style(
                                &adapter,
                                &source,
                                &input,
                                &output,
                                request,
                                apply_style,
                            ),
                            Err(error) => {
                                return report_single_failure(
                                    language,
                                    arguments.json,
                                    &input,
                                    Some(&output),
                                    error,
                                    stdout,
                                    stderr,
                                );
                            }
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        return report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            message!(
                                language,
                                "Live Photo Styles requires the Apple adapter on macOS or --inference-backend portable",
                                "实况风格需要 macOS Apple 适配器或显式指定 --inference-backend portable"
                            ),
                            stdout,
                            stderr,
                        );
                    }
                }
            } else {
                runtime.convert_motion_photo_file_with_request(&source, &input, &output, request)
            };
            match converted {
                Ok(receipt) => {
                    let omitted = receipt.omitted_resource_count();
                    if arguments.json {
                        let outputs = if let Some(package) = receipt.package {
                            vec![package]
                        } else {
                            vec![receipt.image, receipt.video]
                        };
                        return write_single_json_success(
                            &input,
                            "live-photo",
                            &outputs,
                            Some(omitted),
                            stdout,
                        );
                    }
                    if omitted > 0 {
                        let _ = writeln!(
                            stdout,
                            "{}",
                            message!(
                                language,
                                "note: {omitted} source resources remain only in the original input",
                                "提示：{omitted} 项源资源仅保留在原始输入中"
                            )
                        );
                    }
                    if let Some(package) = &receipt.package {
                        return CliOutcome::from_success(
                            writeln!(
                                stdout,
                                "{}",
                                message!(
                                    language,
                                    "converted: {} -> {}",
                                    "已转换：{} -> {}",
                                    input.display(),
                                    package.display()
                                )
                            )
                            .is_ok(),
                        );
                    }
                    CliOutcome::from_success(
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
                        .is_ok(),
                    )
                }
                Err(error) => report_single_failure(
                    language,
                    arguments.json,
                    &input,
                    Some(&output),
                    error.to_string(),
                    stdout,
                    stderr,
                ),
            }
        }
        SourceAsset::ProXdr { .. } => {
            if arguments.motion_format.is_some() {
                return report_single_failure(
                    language,
                    arguments.json,
                    &input,
                    output.as_deref(),
                    message!(
                        language,
                        "--motion-format applies only to Motion Photo inputs",
                        "--motion-format 仅适用于 Motion Photo 输入"
                    ),
                    stdout,
                    stderr,
                );
            }
            request = match target_request(arguments.target, TargetAssetKind::ProXdr, request) {
                Ok(request) => request,
                Err(error) => {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        output.as_deref(),
                        error,
                        stdout,
                        stderr,
                    );
                }
            };
            if let Some(path) = &output {
                if let Err(error) = xdremux_runtime::validate_still_output_path(path) {
                    return report_single_failure(
                        language,
                        arguments.json,
                        &input,
                        Some(path),
                        error.to_string(),
                        stdout,
                        stderr,
                    );
                }
            }
            let output = if arguments.in_place {
                input.clone()
            } else {
                output.unwrap_or_else(|| default_still_output(&input))
            };
            let request = ConversionRequest {
                container: container_for_output(&output),
                ..request
            };
            if apple.portrait_oppo
                && arguments.inference_backend == InferenceBackendPreference::Portable
            {
                return report_model_free_conversion(
                    language,
                    arguments.json,
                    (&input, &output),
                    "pro-xdr",
                    runtime.convert_portable_oppo_portrait_file(&source, &output),
                    stdout,
                    stderr,
                );
            }
            if apple.portrait_any() {
                let use_portable = match arguments.should_use_portable_for_proxdr(apple) {
                    Ok(value) => value,
                    Err(error) => {
                        return report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            error,
                            stdout,
                            stderr,
                        );
                    }
                };
                if use_portable {
                    return run_portable_portrait_convert(
                        language,
                        &runtime,
                        &source,
                        (&input, &output),
                        arguments,
                        stdout,
                        stderr,
                    );
                }
                #[cfg(target_os = "macos")]
                {
                    let adapter = match resolve_apple_adapter_executable() {
                        Ok(path) => path,
                        Err(error) => {
                            return report_single_failure(
                                language,
                                arguments.json,
                                &input,
                                Some(&output),
                                error,
                                stdout,
                                stderr,
                            );
                        }
                    };
                    match runtime.convert_apple_portrait_file_with_profile(
                        &adapter,
                        &source,
                        &output,
                        apple.portrait_profile(),
                    ) {
                        Ok(receipt) => {
                            if arguments.json {
                                return write_single_json_success(
                                    &input,
                                    "pro-xdr",
                                    std::slice::from_ref(&receipt.output),
                                    None,
                                    stdout,
                                );
                            }
                            let ok = if receipt.output == input {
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
                                        receipt.output.display()
                                    )
                                )
                            };
                            CliOutcome::from_success(ok.is_ok())
                        }
                        Err(error) => report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            error.to_string(),
                            stdout,
                            stderr,
                        ),
                    }
                }
                #[cfg(not(target_os = "macos"))]
                unreachable!("non-macOS Portrait routes to portable backend above")
            } else if apple.styles {
                let use_portable = match arguments.should_use_portable_for_proxdr(apple) {
                    Ok(value) => value,
                    Err(error) => {
                        return report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            error,
                            stdout,
                            stderr,
                        );
                    }
                };
                if use_portable {
                    return run_portable_styles_convert(
                        language,
                        &runtime,
                        &source,
                        (&input, &output),
                        arguments,
                        stdout,
                        stderr,
                    );
                }
                #[cfg(target_os = "macos")]
                {
                    let adapter = match resolve_apple_adapter_executable() {
                        Ok(path) => path,
                        Err(error) => {
                            return report_single_failure(
                                language,
                                arguments.json,
                                &input,
                                Some(&output),
                                error,
                                stdout,
                                stderr,
                            );
                        }
                    };
                    match runtime.convert_apple_photographic_styles_file(&adapter, &source, &output)
                    {
                        Ok(receipt) => {
                            if arguments.json {
                                return write_single_json_success(
                                    &input,
                                    "pro-xdr",
                                    std::slice::from_ref(&receipt.output),
                                    None,
                                    stdout,
                                );
                            }
                            let ok = if receipt.output == input {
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
                                        receipt.output.display()
                                    )
                                )
                            };
                            CliOutcome::from_success(ok.is_ok())
                        }
                        Err(error) => report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            error.to_string(),
                            stdout,
                            stderr,
                        ),
                    }
                }
                #[cfg(not(target_os = "macos"))]
                unreachable!("non-macOS Styles routes to portable backend above")
            } else {
                let receipt = match runtime.convert_proxdr_file(&source, &output, request, |_| {}) {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        return report_single_failure(
                            language,
                            arguments.json,
                            &input,
                            Some(&output),
                            error.to_string(),
                            stdout,
                            stderr,
                        );
                    }
                };
                if arguments.json {
                    return write_single_json_success(
                        &input,
                        "pro-xdr",
                        std::slice::from_ref(&output),
                        None,
                        stdout,
                    );
                }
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
                CliOutcome::from_success(printed.is_ok())
            }
        }
    }
}

fn run_cinematic_envelope(
    language: Language,
    arguments: CinematicEnvelopeArgs,
    json_output: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    #[cfg(target_os = "macos")]
    {
        let adapter = match resolve_apple_adapter_executable() {
            Ok(path) => path,
            Err(error) => {
                return report_single_failure(
                    language,
                    json_output,
                    &arguments.input,
                    Some(&arguments.output),
                    error,
                    stdout,
                    stderr,
                );
            }
        };
        match PortableRuntime::new().generate_cinematic_envelope_file(
            adapter,
            &arguments.input,
            &arguments.output,
            &arguments.options,
        ) {
            Ok(receipt) => {
                if json_output {
                    return write_single_json_success(
                        &arguments.input,
                        "cinematic",
                        std::slice::from_ref(&receipt.output),
                        None,
                        stdout,
                    );
                }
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
            Err(error) => report_single_failure(
                language,
                json_output,
                &arguments.input,
                Some(&arguments.output),
                error.to_string(),
                stdout,
                stderr,
            ),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = &arguments.options;
        report_single_failure(
            language,
            json_output,
            &arguments.input,
            Some(&arguments.output),
            message!(
                language,
                "native --apple cinematic requires macOS and Apple's Cinematic frameworks. For center focus use --inference-backend portable --focal-length-35mm MM",
                "原生 --apple cinematic 需要 macOS 和 Apple Cinematic 框架。中心对焦可用 --inference-backend portable --focal-length-35mm MM"
            ),
            stdout,
            stderr,
        )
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
            if file_type.is_symlink()
                || is_hidden_batch_artifact(&path)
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

fn discover_convert_inputs(
    roots: &[PathBuf],
    recursive: bool,
    cinematic: bool,
) -> Result<Vec<PathBuf>, String> {
    if roots.is_empty() {
        return Err("convert requires at least one input".to_owned());
    }

    let mut inputs = Vec::new();
    for path in roots {
        reject_package_input(path)?;
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| format!("input not found {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "convert refuses explicit symlink input: {}",
                path.display()
            ));
        }
        if metadata.is_file() {
            inputs.push(path.clone());
        } else if metadata.is_dir() {
            discover_directory(path, recursive, cinematic, &mut inputs)?;
        } else {
            return Err(format!(
                "input is neither a regular file nor directory: {}",
                path.display()
            ));
        }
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
        return Err("convert discovery found no supported input files".to_owned());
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

fn run_multi_in_place(
    language: Language,
    inputs: Vec<PathBuf>,
    arguments: &ConvertArgs,
    apple: AppleSelection,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for input in inputs {
        let mut item_stdout = Vec::new();
        let mut item_stderr = Vec::new();
        let outcome = run_single_convert(
            language,
            input.clone(),
            Some(input.clone()),
            &ConvertArgs {
                inputs: vec![input.clone()],
                output: None,
                in_place: true,
                recursive: false,
                target: arguments.target,
                motion_format: arguments.motion_format,
                apple: arguments.apple.clone(),
                inference_backend: arguments.inference_backend,
                models_dir: arguments.models_dir.clone(),
                model_profile: arguments.model_profile,
                allow_research_models: arguments.allow_research_models,
                focus_point: arguments.focus_point,
                portrait_aperture: arguments.portrait_aperture,
                apply_style: arguments.apply_style,
                style_tone: arguments.style_tone,
                style_color: arguments.style_color,
                style_intensity: arguments.style_intensity,
                focal_length_35mm: arguments.focal_length_35mm,
                aperture: arguments.aperture,
                jobs: arguments.jobs,
                resume: false,
                categorize: false,
                yes: arguments.yes,
                json: false,
            },
            apple,
            &mut item_stdout,
            &mut item_stderr,
        );
        if outcome == CliOutcome::Success {
            if !arguments.json {
                let _ = stdout.write_all(&item_stdout);
            }
            successes.push(json!({
                "input": path_json(&input),
                "kind": "pro-xdr",
                "status": "converted",
                "outputs": [path_json(&input)],
                "omitted_resource_count": serde_json::Value::Null,
            }));
        } else {
            let error = String::from_utf8_lossy(&item_stderr)
                .trim()
                .trim_start_matches("error: ")
                .trim_start_matches("错误：")
                .to_owned();
            if !arguments.json {
                let _ = writeln!(
                    stderr,
                    "{}",
                    message!(
                        language,
                        "error: failed: {}: {error}",
                        "错误：转换失败：{}：{error}",
                        human_batch_name(&input)
                    )
                );
            }
            failures.push(json!({
                "input": path_json(&input),
                "output": path_json(&input),
                "error": error,
                "published_outputs": [],
                "published_unrecorded": false,
            }));
        }
    }
    let processed = successes.len() + failures.len();
    let succeeded = successes.len();
    let failed = failures.len();
    if arguments.json {
        let value = json!({
            "schema_version": CONVERT_RECEIPT_SCHEMA_VERSION,
            "command": "convert",
            "processed": processed,
            "succeeded": succeeded,
            "skipped_existing": 0,
            "failed": failed,
            "successes": successes,
            "failures": failures,
        });
        if serde_json::to_writer_pretty(&mut *stdout, &value).is_err() || writeln!(stdout).is_err()
        {
            return CliOutcome::Failure;
        }
    } else {
        let _ = writeln!(
            stdout,
            "{}",
            message!(
                language,
                "convert: {processed} processed, {succeeded} succeeded, {failed} failed",
                "转换：已处理 {processed} 项，成功 {succeeded} 项，失败 {failed} 项"
            )
        );
    }
    CliOutcome::from_success(failed == 0)
}

fn run_batch_convert(
    language: Language,
    inputs: Vec<PathBuf>,
    output_dir: Option<PathBuf>,
    arguments: &ConvertArgs,
    apple: AppleSelection,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let explicit_motion_target = arguments.explicit_motion_target();
    let selected_motion_target = arguments.selected_motion_target();
    if let Some(destination) = arguments.target {
        let mut sources = BTreeSet::new();
        for bytes in inputs.iter().filter_map(|input| fs::read(input).ok()) {
            if explicit_motion_target.is_none()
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
                explicit_motion_target,
                heic,
                harmony,
                stderr,
            );
            requires_confirmation |= plan.requires_confirmation;
            print_target_preflight(language, destination, plan, stderr);
        }
        if requires_confirmation
            && confirm_target(language, arguments.yes, stderr) != CliOutcome::Success
        {
            return CliOutcome::Failure;
        }
    }
    let checkpoint_path = if apple.cinematic {
        None
    } else {
        motion_photo_checkpoint_path(output_dir.as_deref(), None)
    };
    if arguments.resume && checkpoint_path.is_none() {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --resume requires --output <DIR> to store durable checkpoint provenance",
                "错误：--resume 需要 --output <DIR> 来保存持久化检查点记录"
            )
        );
        return CliOutcome::Usage;
    }
    let live_photo_output = arguments.live_photo_output();
    let plan_options = BatchPlanOptions {
        output_dir,
        checkpoint_path: checkpoint_path.clone(),
        reuse_existing: arguments.resume,
        categorize_output: arguments.categorize,
        cinematic_output: apple.cinematic,
        photographic_styles: apple.styles,
        live_photo_output,
        motion_target: selected_motion_target,
        motion_video_compatibility: MotionVideoCompatibility::Preserve,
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
    let apple_adapter_executable = if apple.any() {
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
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: Apple feature intents require macOS ImageIO/Vision/Core Image capabilities",
                    "错误：Apple 功能需要 macOS ImageIO/Vision/Core Image 能力"
                )
            );
            return CliOutcome::Failure;
        }
    } else {
        None
    };
    let execution_options = BatchExecutionOptions {
        checkpoint_path,
        reuse_existing: arguments.resume,
        jobs: arguments.jobs,
        apple_adapter_executable,
        motion_target: selected_motion_target,
        target: arguments.target,
        motion_video_compatibility: MotionVideoCompatibility::Preserve,
    };
    let request = apple.request(live_photo_output);
    let receipt = runtime.convert_batch_with_options_and_apple_profiles(
        items,
        request,
        &execution_options,
        apple.portrait_profile(),
        arguments.cinematic_options(),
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
            "schema_version": CONVERT_RECEIPT_SCHEMA_VERSION,
            "command": "convert",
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
                        "error: could not write convert JSON: {error}",
                        "错误：无法写入 convert JSON：{error}"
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
                "convert: {} processed, {} succeeded, {} failed",
                "转换：已处理 {} 项，成功 {} 项，失败 {} 项",
                receipt.processed(),
                receipt.succeeded(),
                receipt.failed()
            )
        );
    }

    CliOutcome::from_success(receipt.is_success())
}

fn run_convert(
    language: Language,
    arguments: ConvertArgs,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> CliOutcome {
    let apple = match AppleSelection::from_features(&arguments.apple) {
        Ok(selection) => selection,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "{}",
                message!(language, "error: {error}", "错误：{error}")
            );
            return CliOutcome::Usage;
        }
    };
    if (arguments.focus_point.is_some() || arguments.portrait_aperture.is_some()) && !apple.portrait
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --focus-point and --portrait-aperture require --apple portrait",
                "错误：--focus-point 和 --portrait-aperture 需要配合 --apple portrait 使用"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.live_apply_style_params().is_some() && !apple.styles {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --apply-style, --style-tone, --style-color, and --style-intensity require --apple styles",
                "错误：--apply-style、--style-tone、--style-color 和 --style-intensity 需要配合 --apple styles 使用"
            )
        );
        return CliOutcome::Usage;
    }
    if (arguments.focal_length_35mm.is_some() || arguments.aperture.is_some()) && !apple.cinematic {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --focal-length-35mm and --aperture require --apple cinematic",
                "错误：--focal-length-35mm 和 --aperture 需要配合 --apple cinematic 使用"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.target.is_some_and(|target| !target.is_apple()) && apple.any() {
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
    if apple.cinematic && arguments.motion_format.is_some() {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --motion-format cannot be combined with --apple cinematic",
                "错误：--motion-format 不能与 --apple cinematic 组合"
            )
        );
        return CliOutcome::Usage;
    }
    if apple.cinematic && (arguments.resume || arguments.categorize || arguments.in_place) {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --apple cinematic does not support --in-place, --categorize, or --resume",
                "错误：--apple cinematic 不支持 --in-place、--categorize 或 --resume"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.in_place && arguments.motion_format.is_some() {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: --in-place applies only to ProXDR/ISO still images",
                "错误：--in-place 仅适用于 ProXDR/ISO 静态照片"
            )
        );
        return CliOutcome::Usage;
    }

    // Native Cinematic is unavailable on this host even if the path is
    // missing. Report that capability before discovery can misclassify a
    // single input as a batch and reject its file destination.
    #[cfg(not(target_os = "macos"))]
    if apple.cinematic
        && arguments.inference_backend != InferenceBackendPreference::Portable
        && arguments.inputs.len() == 1
    {
        return run_single_convert(
            language,
            arguments.inputs[0].clone(),
            arguments.output.clone(),
            &arguments,
            apple,
            stdout,
            stderr,
        );
    }

    let single_file_root = arguments.inputs.len() == 1
        && fs::symlink_metadata(&arguments.inputs[0])
            .map(|meta| meta.is_file())
            .unwrap_or(false);

    if arguments.live_apply_style_params().is_some()
        && (!single_file_root
            || arguments.in_place
            || arguments.resume
            || arguments.categorize
            || arguments
                .output
                .as_deref()
                .is_some_and(is_output_directory_hint)
            || is_dng_input(&arguments.inputs[0]))
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(language,
            "error: active Live Photo Styles require one Motion Photo and a new pair or PVT output",
            "错误：主动应用实况照片风格需要单个动态照片输入和新的配对或 PVT 输出")
        );
        return CliOutcome::Usage;
    }
    if (apple.cinematic || apple.portrait_oppo)
        && arguments.inference_backend == InferenceBackendPreference::Portable
        && (!single_file_root
            || arguments.in_place
            || arguments.categorize
            || arguments.resume
            || arguments
                .output
                .as_deref()
                .is_some_and(is_output_directory_hint))
    {
        let _ = writeln!(
            stderr,
            "{}",
            message!(
                language,
                "error: portable cinematic and portrait-oppo require one file and a new output",
                "错误：便携式 cinematic 和 portrait-oppo 需要单个输入文件和新的输出文件"
            )
        );
        return CliOutcome::Usage;
    }
    if arguments.in_place {
        if single_file_root {
            let input = arguments.inputs[0].clone();
            return run_single_convert(
                language,
                input.clone(),
                Some(input),
                &arguments,
                apple,
                stdout,
                stderr,
            );
        }
        let inputs = match discover_convert_inputs(
            &arguments.inputs,
            arguments.recursive,
            apple.cinematic,
        ) {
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
        return run_multi_in_place(language, inputs, &arguments, apple, stdout, stderr);
    }

    let output_is_dir = arguments
        .output
        .as_deref()
        .is_some_and(is_output_directory_hint);

    if single_file_root && !arguments.categorize && !arguments.resume && !output_is_dir {
        let input = arguments.inputs[0].clone();
        return run_single_convert(
            language,
            input,
            arguments.output.clone(),
            &arguments,
            apple,
            stdout,
            stderr,
        );
    }

    if let Some(path) = &arguments.output {
        if path.is_file() {
            let _ = writeln!(
                stderr,
                "{}",
                message!(
                    language,
                    "error: --output must be a directory when converting multiple inputs, directories, or using --categorize/--resume: {}",
                    "错误：处理多个输入、目录或使用 --categorize/--resume 时，--output 必须是目录：{}",
                    path.display()
                )
            );
            return CliOutcome::Usage;
        }
    }

    let inputs =
        match discover_convert_inputs(&arguments.inputs, arguments.recursive, apple.cinematic) {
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

    run_batch_convert(
        language,
        inputs,
        arguments.output.clone(),
        &arguments,
        apple,
        stdout,
        stderr,
    )
}

pub fn run_from<I, S>(args: I, stdout: &mut impl Write, stderr: &mut impl Write) -> u8
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args = args.into_iter().map(Into::into).collect::<Vec<_>>();
    let language = i18n::resolve(&args, |name| std::env::var_os(name));
    if args.is_empty() {
        return write_command_help(Cli::command(), language, stdout).exit_code();
    }
    let cli = match parse_cli_language(args, language) {
        Ok(cli) => cli,
        Err(error) => return write_clap_error(language, error, stdout, stderr).exit_code(),
    };
    let language = cli.lang.unwrap_or(language);
    let outcome = match cli.command {
        RootCommand::Convert(arguments) => run_convert(language, arguments, stdout, stderr),
        RootCommand::HdrLook(arguments) => hdr_look::run(language, arguments, stdout, stderr),
        RootCommand::Categorize(arguments) => categorize::run(language, arguments, stdout, stderr),
        RootCommand::Models(arguments) => models::run(language, arguments, stdout, stderr),
    };
    outcome.exit_code()
}

pub fn run_dev_from<I, S>(args: I, stdout: &mut impl Write, stderr: &mut impl Write) -> u8
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let args = args.into_iter().map(Into::into).collect::<Vec<_>>();
    let language = i18n::resolve(&args, |name| std::env::var_os(name));
    if args.is_empty() {
        return write_command_help(DevCli::command(), language, stdout).exit_code();
    }
    let cli = match parse_dev_cli_language(args, language) {
        Ok(cli) => cli,
        Err(error) => return write_clap_error(language, error, stdout, stderr).exit_code(),
    };
    let language = cli.lang.unwrap_or(language);
    let outcome = match cli.command {
        DevCommand::Inspect(arguments) => {
            run_inspect(language, arguments.input, arguments.json, stdout, stderr)
        }
        DevCommand::Validate(arguments) => validate::run(language, arguments, stdout, stderr),
        DevCommand::ReconstructStyles(arguments) => {
            reconstruct_styles::run(arguments, stdout, stderr)
        }
        DevCommand::LiveStyleBench(arguments) => live_style_bench::run(arguments, stdout, stderr),
    };
    outcome.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn parse(args: &[&str]) -> Cli {
        parse_cli(args.iter().map(OsString::from)).expect("arguments should parse")
    }

    fn parse_dev(args: &[&str]) -> DevCli {
        parse_dev_cli(args.iter().map(OsString::from)).expect("dev arguments should parse")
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
    fn no_arguments_prints_help_with_only_public_commands() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(run_from(Vec::<&str>::new(), &mut stdout, &mut stderr), 0);
        let output = String::from_utf8(stdout).unwrap();
        assert!(output.contains("Commands:"));
        assert!(output.contains("convert"));
        assert!(output.contains("hdr-look"));
        assert!(output.contains("categorize"));
        assert!(output.contains("models"));
        for removed in [
            "batch",
            "inspect",
            "validate",
            "reconstruct-styles",
            "dng-styles",
        ] {
            assert!(
                !output.contains(removed),
                "public help must not expose {removed}: {output}"
            );
        }
        assert!(stderr.is_empty());
    }

    #[test]
    fn dev_cli_exposes_internal_diagnostic_commands() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_dev_from(Vec::<&str>::new(), &mut stdout, &mut stderr),
            0
        );
        let output = String::from_utf8(stdout).unwrap();
        assert!(output.contains("inspect"));
        assert!(output.contains("validate"));
        assert!(output.contains("reconstruct-styles"));
        assert!(stderr.is_empty());
    }

    #[test]
    fn public_cli_rejects_removed_subcommands_and_legacy_flags() {
        for bad in [
            vec!["batch", "a.heic"],
            vec!["inspect", "a.heic"],
            vec!["validate", "a.heic"],
            vec!["dng-styles", "--input", "a.dng", "--output", "out.heic"],
            vec![
                "reconstruct-styles",
                "--input",
                "a.heic",
                "--output-dir",
                "out",
            ],
            vec!["convert", "--input", "a.heic"],
            vec!["convert", "--input-dir", "dir"],
            vec!["convert", "a.heic", "--output-dir", "out"],
            vec!["convert", "a.heic", "--oppo-compatible"],
            vec!["convert", "a.heic", "--live-photo-output", "pvt"],
            vec!["convert", "a.heic", "--motion-target", "google-jpeg"],
            vec!["convert", "a.heic", "--motion-video", "a.mov"],
            vec!["convert", "a.heic", "--motion-video-compat", "preserve"],
            vec!["convert", "a.heic", "--motion-report-json"],
            vec!["convert", "a.heic", "--hdr-profile", "bt2020-pq"],
            vec!["convert", "a.heic", "--jpeg-registered-metadata"],
            vec!["convert", "a.heic", "--apple-portrait"],
            vec!["convert", "a.heic", "--apple-portrait-oppo"],
            vec!["convert", "a.heic", "--apple-styles"],
            vec!["convert", "a.mp4", "--apple-cinematic"],
            vec![
                "convert",
                "a.mp4",
                "--apple",
                "cinematic",
                "--cinematic-camera-estimate",
                "c.json",
            ],
            vec!["convert", "a.heic", "--skip-existing"],
            vec!["convert", "a.heic", "--checkpoint", "cp"],
            vec!["convert", "a.heic", "--accept-unverified-target"],
            vec!["hdr-look", "a.heic", "--max-edge", "512"],
            vec!["hdr-look", "a.heic", "--output-dir", "out"],
            vec!["hdr-look", "a.heic", "--live-photo-output", "pvt"],
            vec!["categorize", "--input", "a.heic", "--output-dir", "out"],
            vec!["categorize", "a.heic", "-o", "out", "--require-plan", "abc"],
        ] {
            assert!(
                parse_cli(bad.iter().map(OsString::from)).is_err(),
                "expected removed CLI syntax to fail: {bad:?}"
            );
        }
    }

    #[test]
    fn convert_parses_unified_inputs_target_motion_format_and_apple() {
        let cli = parse(&[
            "convert",
            "a.heic",
            "dir/",
            "-o",
            "out",
            "-r",
            "--target",
            "oppo",
            "--motion-format",
            "jpeg",
            "-j",
            "2",
            "--resume",
            "--categorize",
            "-y",
            "--json",
        ]);
        let RootCommand::Convert(args) = cli.command else {
            panic!("expected convert");
        };
        assert_eq!(
            args.inputs,
            vec![PathBuf::from("a.heic"), PathBuf::from("dir/")]
        );
        assert_eq!(args.output, Some(PathBuf::from("out")));
        assert!(args.recursive);
        assert_eq!(args.target, Some(ConversionTarget::Oppo));
        assert_eq!(args.motion_format, Some(MotionFormat::Jpeg));
        assert_eq!(args.jobs, 2);
        assert!(args.resume);
        assert!(args.categorize);
        assert!(args.yes);
        assert!(args.json);
    }

    #[test]
    fn apple_enum_parses_single_and_comma_lists_and_rejects_unsupported_combinations() {
        let cli = parse(&["convert", "a.heic", "--apple", "portrait,styles"]);
        let RootCommand::Convert(args) = cli.command else {
            panic!("expected convert");
        };
        assert_eq!(
            args.apple,
            vec![AppleFeature::Portrait, AppleFeature::Styles]
        );
        assert!(AppleSelection::from_features(&args.apple).is_err());

        let dedup = AppleSelection::from_features(&[AppleFeature::Styles, AppleFeature::Styles])
            .expect("duplicate feature should deduplicate");
        assert!(dedup.styles);
        assert!(!dedup.portrait_any());

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_from(
            ["convert", "a.heic", "--apple", "portrait,styles"],
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, 2);
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("not yet supported"));
    }

    #[test]
    fn cinematic_options_require_apple_cinematic() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_from(
                ["convert", "a.mp4", "--focal-length-35mm", "28"],
                &mut stdout,
                &mut stderr
            ),
            2
        );
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("--apple cinematic"));

        let cli = parse(&[
            "convert",
            "a.mp4",
            "--apple",
            "cinematic",
            "--focal-length-35mm",
            "35",
            "--aperture",
            "1.8",
        ]);
        let RootCommand::Convert(args) = cli.command else {
            panic!("expected convert");
        };
        let options = args.cinematic_options();
        assert_eq!(
            options.focal_length,
            xdremux_runtime::CinematicFocalLength::Assumed(35.0)
        );
        assert_eq!(options.aperture, 1.8);
    }

    #[test]
    fn in_place_conflicts_with_output_resume_and_categorize() {
        for bad in [
            vec!["convert", "a.heic", "--in-place", "-o", "b.heic"],
            vec!["convert", "a.heic", "--in-place", "--resume"],
            vec!["convert", "a.heic", "--in-place", "--categorize"],
        ] {
            assert!(
                parse_cli(bad.iter().map(OsString::from)).is_err(),
                "expected conflict for {bad:?}"
            );
        }
    }

    #[test]
    fn double_dash_allows_paths_starting_with_dash() {
        let dev = parse_dev(&["inspect", "--", "-sample.heic"]);
        let DevCommand::Inspect(args) = dev.command else {
            panic!("expected inspect");
        };
        assert_eq!(args.input, PathBuf::from("-sample.heic"));
    }

    #[test]
    fn batch_discovery_ignores_generated_outputs_and_pvt_packages() {
        let root = unique_dir("discover");
        let nested = root.join("nested");
        let pvt = root.join("capture.pvt");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&pvt).unwrap();
        fs::write(root.join("a.heic"), b"a").unwrap();
        fs::write(root.join("a.xdremux.heic"), b"gen").unwrap();
        fs::write(root.join("a.xdremuxMP.heic"), b"gen").unwrap();
        fs::write(nested.join("b.jpg"), b"b").unwrap();
        fs::write(pvt.join("inside.heic"), b"pvt").unwrap();

        let shallow = discover_convert_inputs(std::slice::from_ref(&root), false, false).unwrap();
        assert_eq!(shallow, vec![root.join("a.heic")]);

        let deep = discover_convert_inputs(std::slice::from_ref(&root), true, false).unwrap();
        assert_eq!(deep, vec![root.join("a.heic"), nested.join("b.jpg")]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn clap_command_definitions_are_internally_consistent() {
        Cli::command().debug_assert();
        DevCli::command().debug_assert();
    }

    #[test]
    fn portable_inference_flags_and_models_subcommand_parse_cleanly() {
        let cli = parse(&[
            "convert",
            "photo.jpg",
            "--apple",
            "portrait",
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
        let apple = AppleSelection::from_features(&args.apple).unwrap();
        assert_eq!(args.inference_backend, InferenceBackendPreference::Portable);
        assert_eq!(args.model_profile, PortableModelProfile::HighQuality);
        assert!(args.allow_research_models);
        assert_eq!(args.focus_point, Some((0.4, 0.6)));
        assert_eq!(args.portrait_aperture, Some(2.0));
        assert!(args.should_use_portable_for_proxdr(apple).unwrap());

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        assert_eq!(
            run_from(
                ["convert", "photo.jpg", "--focus-point", "0.5,0.5"],
                &mut stdout,
                &mut stderr
            ),
            2
        );
        assert!(String::from_utf8(stderr)
            .unwrap()
            .contains("--apple portrait"));

        assert!(Cli::try_parse_from([
            "xdremux",
            "convert",
            "photo.jpg",
            "--apple",
            "portrait",
            "--focus-point",
            "1.5,0.5",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "xdremux",
            "convert",
            "photo.jpg",
            "--apple",
            "portrait",
            "--portrait-aperture",
            "0.5",
        ])
        .is_err());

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
    fn dng_styles_texture_backend_flags_route_through_convert() {
        let default_cli = parse(&[
            "convert",
            "photo.dng",
            "-o",
            "out.heic",
            "--apple",
            "styles",
        ]);
        let RootCommand::Convert(default_args) = default_cli.command else {
            panic!("expected convert");
        };
        assert_eq!(
            default_args.inference_backend,
            InferenceBackendPreference::Auto
        );
        assert_eq!(default_args.model_profile, PortableModelProfile::Standard);
        assert!(!default_args.allow_research_models);
        assert!(!default_args.uses_portable_dng_texture());

        let portable_cli = parse(&[
            "convert",
            "photo.dng",
            "-o",
            "out.heic",
            "--apple",
            "styles",
            "--inference-backend",
            "portable",
            "--models-dir",
            "models-dir",
            "--model-profile",
            "high-quality",
            "--allow-research-models",
        ]);
        let RootCommand::Convert(portable_args) = portable_cli.command else {
            panic!("expected convert");
        };
        assert!(portable_args.uses_portable_dng_texture());

        let auto_override_cli = parse(&[
            "convert",
            "photo.dng",
            "-o",
            "out.heic",
            "--apple",
            "styles",
            "--models-dir",
            "models-dir",
        ]);
        let RootCommand::Convert(auto_override) = auto_override_cli.command else {
            panic!("expected convert");
        };
        assert!(auto_override.uses_portable_dng_texture());

        let apple_cli = parse(&[
            "convert",
            "photo.dng",
            "-o",
            "out.heic",
            "--apple",
            "styles",
            "--inference-backend",
            "apple",
            "--models-dir",
            "models-dir",
        ]);
        let RootCommand::Convert(apple_args) = apple_cli.command else {
            panic!("expected convert");
        };
        assert!(!apple_args.uses_portable_dng_texture());
    }

    #[test]
    fn active_styles_never_silently_falls_back_to_batch_or_still() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("still.jpg");
        std::fs::write(&input, b"protected").unwrap();
        let output = temp.path().join("new.heic");
        for path in [temp.path(), input.as_path()] {
            let mut err = Vec::new();
            let status = run_from(
                [
                    "convert",
                    path.to_str().unwrap(),
                    "--apple",
                    "styles",
                    "--apply-style",
                    "amber",
                    "-o",
                    output.to_str().unwrap(),
                ],
                &mut Vec::new(),
                &mut err,
            );
            assert_ne!(status, 0);
            assert!(String::from_utf8_lossy(&err).contains("Motion Photo"));
            assert!(!output.exists());
            assert_eq!(std::fs::read(&input).unwrap(), b"protected");
        }
    }

    #[test]
    fn convert_parses_mode_b_apply_style_flags_and_enforces_apple_styles_gate() {
        let cli = parse(&[
            "convert",
            "motion.jpg",
            "--apple",
            "styles",
            "--apply-style",
            "amber",
            "--style-tone",
            "-0.25",
            "--style-color",
            "0.35",
            "--style-intensity",
            "0.85",
        ]);
        let RootCommand::Convert(args) = cli.command else {
            panic!("expected convert");
        };
        let params = args
            .live_apply_style_params()
            .expect("Mode B params should be present");
        assert_eq!(params.cast, xdremux_engine::AppleLiveStyleCast::Amber);
        assert!((params.tone - (-0.25)).abs() < 1e-6);
        assert!((params.color - 0.35).abs() < 1e-6);
        assert!((params.intensity - 0.85).abs() < 1e-6);

        // Reject Mode B flags without --apple styles.
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_from(
            ["convert", "motion.jpg", "--apply-style", "gold"],
            &mut out,
            &mut err,
        );
        assert_eq!(code, 2);
        assert!(String::from_utf8_lossy(&err).contains("--apple styles"));
    }
}
