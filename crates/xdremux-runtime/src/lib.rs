#![forbid(unsafe_code)]

mod android_motion_photo;
#[cfg(target_os = "macos")]
mod apple_adapter;
#[cfg(target_os = "macos")]
mod apple_live_styles;
#[cfg(target_os = "macos")]
mod apple_profile;
mod apple_styles;
#[cfg(target_os = "macos")]
pub use apple_styles::dng::{
    generate_dng_styles, generate_dng_styles_with_options, DngStylesOptions, DngTextureBackend,
};
#[cfg(target_os = "macos")]
mod apple_texture;
mod batch;
mod batch_checkpoint;
mod batch_transaction;
mod categorize;
#[cfg(target_os = "macos")]
mod cinematic_camera;
mod harmony_motion;
mod hdr_look;
mod heic_sdr_jpeg;
mod heif_audit;
pub use heif_audit::{
    inspect_heif_graph, inspect_heif_graph_bytes, HeifGraphAudit, HeifItemAudit,
    HeifReferenceAudit, StyleMetadataAudit, TextureMetadataAudit, TexturePersonAudit,
};
mod huawei_live_photo;
pub mod infer_client;
mod jpeg_export;
mod live_photo;
mod live_photo_package;
mod live_style_bench;
mod live_styles_shared;
pub use live_style_bench::{
    inspect_live_style_movie, splice_live_photo_ablation, strip_live_photo_styles, AuxTrackSummary,
    LiveStyleAblation, LiveStyleMovieReport, LiveStyleSpliceReceipt, LiveStyleStripReceipt,
};
mod oppo_portrait;
mod oppo_tail;
mod portable_live;
pub use portable_live::{prepare_portable_live_styles, PortableLiveStyleGuides};
mod portable_portrait;
mod portable_styles;
mod portable_texture;
#[cfg(target_os = "macos")]
mod style_reconstruction;
#[cfg(target_os = "macos")]
mod system_heif_hdr;
#[cfg(target_os = "macos")]
mod tool_process;
mod validation;
mod vendor_motion_metadata;
mod vivo_combined;
#[cfg(target_os = "macos")]
pub use style_reconstruction::{reconstruct_styles_hdr, reconstruct_styles_hdr_with_display};

#[cfg(target_os = "macos")]
pub use apple_adapter::AppleStylePropertiesFacts;
pub use batch::{
    plan_batch_items, BatchAssetKind, BatchExecutionOptions, BatchFailure, BatchItem,
    BatchPlanOptions, BatchReceipt, BatchSuccess, BatchSuccessDisposition,
    CinematicEnvelopeOptions, CinematicFocalLength,
};
pub use batch_checkpoint::{motion_photo_checkpoint_path, DEFAULT_MOTION_PHOTO_CHECKPOINT_NAME};
pub use batch_transaction::SCHEMA_VERSION as MOTION_PHOTO_CHECKPOINT_SCHEMA_VERSION;
#[cfg(target_os = "macos")]
pub use cinematic_camera::CinematicFocalLengthSource;
pub use harmony_motion::is_harmony_motion_photo;
pub use infer_client::{
    discover_infer_executable, discover_models_dir, InferCapabilities, PortableInferClient,
    PortableInferConfig, PortableMetricDepth, PortablePortraitObservations,
    PortableStylesObservations,
};

#[cfg(target_os = "macos")]
pub fn validate_apple_styles_file(
    executable: impl AsRef<Path>,
    input: impl AsRef<Path>,
) -> Result<()> {
    apple_texture::validate_existing(executable.as_ref(), input.as_ref())
}
pub use android_motion_photo::{
    resolve_motion_output_target, AndroidMotionPhotoFileReceipt, AndroidMotionPhotoPairSource,
    AndroidMotionResourceAudit, AndroidMotionResourceOperation,
};
pub use categorize::{
    CategorizeDisposition, CategorizeItemReceipt, CategorizeMode, CategorizeReceipt,
};
pub use hdr_look::{
    plan_hdr_look, plan_hdr_look_with_live_output, render_hdr_look, HdrLookItem, HdrLookPlan,
    HdrLookReceipt, HdrLookResult, HdrLookStatus, HdrLookVideoReceipt,
};
pub use live_photo::LivePhotoFileReceipt;
pub use live_photo_package::validate_still_output_path;
pub use live_photo_package::LivePhotoPackagePublicationError;
pub use oppo_portrait::{ApplePortraitSemanticProfile, ApplePortraitSourcePreflight};
pub use portable_portrait::{PortablePortraitFileReceipt, PortablePortraitOptions};
pub use portable_styles::{PortableStylesFileReceipt, PortableStylesOptions};
#[cfg(target_os = "macos")]
pub use system_heif_hdr::SystemHeifHdrReport;
pub use validation::{
    reconstruct_dual_layer_jpeg_hdr, reconstruct_hdr_gain_map, validate_dual_layer_jpeg,
    validate_media_file, validate_media_file_with_profile, validate_portable_portrait_file,
    validate_portable_styles_file, DualLayerJpegValidationReport, GainMapValidationProfile,
    IsoHdrSemanticsReport, IsoHdrValidationReport, LivePhotoValidationReport,
    PortablePortraitValidationReport, PortableStylesValidationReport,
    RegisteredHdrProcessingReport, ValidationReport,
};
pub use vendor_motion_metadata::{VendorMetadataCarry, VendorMetadataReport, VendorRoute};
pub use xdremux_heif::PhotographicStylesAssembly;

use std::error::Error;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::fs;

use atomic_write_file::AtomicWriteFile;
use xdremux_codec::{
    GainMapTileEncodeRequest, JpegRasterDecodeRequest, LibHeifProvider, Raster8, RasterPixelFormat,
    ZuneJpegProvider,
};
use xdremux_container::{extract, ExtractedLhdr, ExtractionMode as ContainerExtractionMode};
use xdremux_engine::{
    execute_conversion, gain_map_source_profile_from_jpeg, ArtifactBuilder, ArtifactPublisher,
    ArtifactValidator, CapabilityInventory, ConversionAnalysis, ConversionPlan, ConversionRequest,
    ExecutionError, ExecutionStage, GainMapChannels, GainMapTileEncoder, HdrExportProfile,
    OperationCapability, OutputContainer, RasterDecoder,
};
use xdremux_format::probe_jpeg_frame_profile;
use xdremux_format::Sha256;
use xdremux_hdr::{
    make_private_gain_map_info_floats, reconstruct_gain_map, resolve,
    ExtractionMode as HdrExtractionMode, GainMapRaster, ResolvedScale,
};
use xdremux_heif::{
    assemble_iso_gain_map_heif, assemble_photographic_styles_heif, validate_gain_map_structure,
    DirectHevcGainMap, GainMapChannels as HeifGainMapChannels,
    GainMapEncodeProfile as HeifGainMapEncodeProfile, GainMapTile, IsoGainMapAssembly,
};
#[cfg(target_os = "macos")]
use xdremux_metadata::make_apple_portrait_focus_xmp;
pub use xdremux_metadata::HdrTransfer;
use xdremux_metadata::{make_apple_tmap_payload, make_hdrgm_xmp};

fn hdr_profile_transfer(profile: HdrExportProfile) -> Option<xdremux_metadata::HdrTransfer> {
    match profile {
        HdrExportProfile::Compatible => None,
        HdrExportProfile::Bt2020Pq => Some(xdremux_metadata::HdrTransfer::Pq),
        HdrExportProfile::Bt2020Hlg => Some(xdremux_metadata::HdrTransfer::Hlg),
    }
}

#[cfg(target_os = "macos")]
const APPLE_PORTRAIT_BASE_QUALITY: f64 = 0.9;

#[derive(Debug, Clone)]
pub struct RuntimeError {
    context: &'static str,
    detail: String,
    source: Option<Arc<dyn Error + Send + Sync>>,
}

impl RuntimeError {
    pub(crate) fn new(context: &'static str, detail: impl Into<String>) -> Self {
        Self {
            context,
            detail: detail.into(),
            source: None,
        }
    }

    pub(crate) fn external(
        context: &'static str,
        error: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            context,
            detail: error.to_string(),
            source: Some(Arc::new(error)),
        }
    }
}

// Preserve the public error's existing diagnostic equality contract. The
// retained cause enables inspection/downcasting; pointer identity is not an
// equality condition, and cloning must not flatten the error chain.
impl PartialEq for RuntimeError {
    fn eq(&self, other: &Self) -> bool {
        self.context == other.context && self.detail == other.detail
    }
}

impl Eq for RuntimeError {}

// Display remains complete for existing CLI/JSON callers. Chain-aware callers
// should not concatenate this legacy diagnostic with its source a second time.
impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.context, self.detail)
    }
}

impl Error for RuntimeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}

pub type Result<T> = std::result::Result<T, RuntimeError>;

#[derive(Debug, Clone)]
pub struct PreparedProXdr {
    pub analysis: ConversionAnalysis,
    pub extracted: ExtractedLhdr,
    pub scale: ResolvedScale,
    /// HDR metadata the source declares for its derived HDR image, with the
    /// carriers that supplied each value.
    pub hdr_metadata: xdremux_heif::SourceHdrMetadata,
}

/// Source facts of a standalone ISO dual-layer HEIF.
///
/// This source keeps its own compressed base and tone-map payload. It has no
/// vendor extension block, so no OPPO tail is written for it.
#[derive(Debug, Clone)]
pub struct PreparedIsoHeif {
    pub semantics: xdremux_heif::GainMapSemantics,
    /// Source tone-map payload; the gain-map operation keeps its exact bytes.
    pub tmap_payload: Vec<u8>,
    pub hdr_metadata: xdremux_heif::SourceHdrMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteConversionReceipt {
    pub plan: ConversionPlan,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileConversionReceipt {
    pub plan: ConversionPlan,
    pub output: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotographicStylesFileReceipt {
    pub output: PathBuf,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq)]
pub struct CinematicEnvelopeFileReceipt {
    pub output: PathBuf,
    pub processed_frames: u64,
    pub camera_estimate: Option<xdremux_engine::CinematicCameraSummary>,
    pub focal_length_source: CinematicFocalLengthSource,
    pub focal_length_35mm: f32,
    pub aperture: f32,
    pub disparity_track_written: bool,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplePortraitFileReceipt {
    pub output: PathBuf,
    pub auxiliary: xdremux_engine::AppleImageAuxiliaryFacts,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PortableRuntime {
    jpeg: ZuneJpegProvider,
    heif: LibHeifProvider,
}

impl PortableRuntime {
    pub const fn new() -> Self {
        Self {
            jpeg: ZuneJpegProvider::new(),
            heif: LibHeifProvider::new(),
        }
    }

    /// Write a pending, center-focused MOV with a user-selected virtual lens.
    /// Only a structural receipt is possible without a separate consumer.
    pub fn generate_portable_cinematic_file(
        &self,
        input: &Path,
        output: &Path,
        options: &CinematicEnvelopeOptions,
    ) -> Result<PathBuf> {
        use std::io::Read;
        const CONTEXT: &str = "portable Cinematic";
        const MAX_BYTES: u64 = 512 * 1024 * 1024;
        check_new_output(output, "mov")?;
        let CinematicFocalLength::Assumed(focal) = options.focal_length else {
            return Err(RuntimeError::new(
                CONTEXT,
                "specify --focal-length-35mm for the virtual lens",
            ));
        };
        let io = |e| RuntimeError::external(CONTEXT, e);
        let file = fs::File::open(input).map_err(io)?;
        let metadata = file.metadata().map_err(io)?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Err(RuntimeError::new(
                CONTEXT,
                "expected a regular file up to 512 MiB",
            ));
        }
        let mut source = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut source)
            .map_err(io)?;
        if source.len() as u64 != metadata.len() {
            return Err(RuntimeError::new(CONTEXT, "source size changed"));
        }
        let digest = Sha256::digest(&source);
        let bytes =
            xdremux_motion_photo::add_cinematic_center_focus(&source, focal, options.aperture)
                .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        drop(source);
        let mut recheck = Sha256::new();
        let mut input = fs::File::open(input).map_err(io)?.take(MAX_BYTES + 1);
        let mut buffer = [0; 65536];
        loop {
            let n = input.read(&mut buffer).map_err(io)?;
            if n == 0 {
                break;
            }
            recheck.update(&buffer[..n]);
        }
        if recheck.finalize() != digest {
            return Err(RuntimeError::new(
                CONTEXT,
                "source changed during conversion",
            ));
        }
        publish_new_bytes(output, &bytes)
    }

    /// Create a lightweight pending Cinematic MOV for ordinary video.
    /// Apple Vision and Portrait/Cinematic SPIs derive timed frame data; the
    /// raster disparity buffers stay transient so Photos can own materializing
    /// that resource after import. The source is never replaced.
    #[cfg(target_os = "macos")]
    pub fn generate_cinematic_envelope_file(
        &self,
        executable: impl AsRef<Path>,
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        options: &CinematicEnvelopeOptions,
    ) -> Result<CinematicEnvelopeFileReceipt> {
        use std::fs::File;
        use std::io::Read;

        live_photo_package::validate_output_parent(output.as_ref())?;
        let input = input
            .as_ref()
            .canonicalize()
            .map_err(|error| RuntimeError::external("Cinematic input", error))?;
        if !input.is_file() {
            return Err(RuntimeError::new(
                "Cinematic input",
                "input is not a regular file",
            ));
        }
        let aperture = options.aperture;
        if let CinematicFocalLength::Assumed(focal) = options.focal_length {
            if !focal.is_finite() || !(1.0..=300.0).contains(&focal) {
                return Err(RuntimeError::new(
                    "Cinematic configuration",
                    "35mm-equivalent focal length must be finite and between 1 and 300",
                ));
            }
        }
        if !aperture.is_finite() || !(1.0..=64.0).contains(&aperture) {
            return Err(RuntimeError::new(
                "Cinematic configuration",
                "aperture must be finite and between 1 and 64",
            ));
        }

        let requested_output = output.as_ref();
        if !requested_output
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mov"))
        {
            return Err(RuntimeError::new(
                "Cinematic output",
                "Cinematic output must use the .mov extension",
            ));
        }
        let output_name = requested_output
            .file_name()
            .ok_or_else(|| RuntimeError::new("Cinematic output", "output must name a file"))?;
        let output_parent = requested_output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()
            .map_err(|error| RuntimeError::external("Cinematic output parent", error))?;
        let output = output_parent.join(output_name);
        if output.exists() {
            return Err(RuntimeError::new(
                "Cinematic output",
                format!("refusing to replace existing file {}", output.display()),
            ));
        }
        if input == output {
            return Err(RuntimeError::new(
                "Cinematic output",
                "output must not replace the source video",
            ));
        }

        let mut source_digest = Sha256::new();
        let mut source_file = File::open(&input)
            .map_err(|error| RuntimeError::external("Cinematic source hash", error))?;
        let mut buffer = [0_u8; 1024 * 1024];
        loop {
            let count = source_file
                .read(&mut buffer)
                .map_err(|error| RuntimeError::external("Cinematic source hash", error))?;
            if count == 0 {
                break;
            }
            source_digest.update(&buffer[..count]);
        }
        let original_digest = source_digest.finalize();
        let staging = tempfile::Builder::new()
            .prefix(".xdremux-cinematic-")
            .tempdir_in(&output_parent)
            .map_err(|error| RuntimeError::external("Cinematic staging", error))?;
        let source_hash: String = original_digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let camera = cinematic_camera::resolve(
            executable.as_ref(),
            &input,
            staging.path(),
            &options.focal_length,
            &source_hash,
        )?;
        let focal_length_35mm = camera.focal;
        let candidate = staging.path().join("pending-cinematic.mov");
        let adapter = apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf());
        let facts =
            adapter.generate_cinematic_envelope(&input, &candidate, focal_length_35mm, aperture)?;
        if facts.focal_length_35mm != focal_length_35mm || facts.aperture != aperture {
            return Err(RuntimeError::new(
                "Cinematic adapter protocol",
                "adapter camera values do not match the requested focal length and aperture",
            ));
        }
        let candidate_metadata = fs::metadata(&candidate)
            .map_err(|error| RuntimeError::external("Cinematic candidate", error))?;
        if !candidate_metadata.is_file() || candidate_metadata.len() == 0 {
            return Err(RuntimeError::new(
                "Cinematic candidate",
                "Apple adapter returned an empty output",
            ));
        }

        let mut final_digest = Sha256::new();
        let mut source_file = File::open(&input)
            .map_err(|error| RuntimeError::external("Cinematic source recheck", error))?;
        loop {
            let count = source_file
                .read(&mut buffer)
                .map_err(|error| RuntimeError::external("Cinematic source recheck", error))?;
            if count == 0 {
                break;
            }
            final_digest.update(&buffer[..count]);
        }
        if original_digest[..] != final_digest.finalize()[..] {
            return Err(RuntimeError::new(
                "Cinematic source recheck",
                "source changed while the Cinematic envelope was being generated",
            ));
        }
        fs::hard_link(&candidate, &output)
            .map_err(|error| RuntimeError::external("Cinematic publication", error))?;

        Ok(CinematicEnvelopeFileReceipt {
            output,
            processed_frames: facts.processed_frames,
            camera_estimate: camera.estimate,
            focal_length_source: camera.source,
            focal_length_35mm: facts.focal_length_35mm,
            aperture: facts.aperture,
            disparity_track_written: facts.disparity_track_written,
        })
    }

    pub fn capability_inventory(&self) -> Result<CapabilityInventory> {
        let heif = self
            .heif
            .capability_inventory()
            .map_err(|error| RuntimeError::external("portable HEIF capabilities", error))?;
        let mut operations = heif.iter().collect::<Vec<_>>();
        operations.push(OperationCapability::RasterDecoder(
            xdremux_engine::GainMapCodec::Jpeg,
        ));
        Ok(CapabilityInventory::new(operations))
    }

    #[cfg(target_os = "macos")]
    pub fn capability_inventory_with_apple_adapter(
        &self,
        executable: impl AsRef<Path>,
    ) -> Result<CapabilityInventory> {
        let mut operations = self.capability_inventory()?.iter().collect::<Vec<_>>();
        let adapter = apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf());
        operations.extend(adapter.capabilities()?.operation_capabilities());
        Ok(CapabilityInventory::new(operations))
    }

    #[cfg(target_os = "macos")]
    pub fn apple_image_auxiliary_facts(
        &self,
        executable: impl AsRef<Path>,
        input: impl AsRef<Path>,
    ) -> Result<xdremux_engine::AppleImageAuxiliaryFacts> {
        apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf())
            .imageio_auxiliary_facts(input.as_ref())
    }

    #[cfg(target_os = "macos")]
    pub fn apple_semantic_style_properties_facts(
        &self,
        executable: impl AsRef<Path>,
        metadata: &[u8],
        expected_style_data: &[u8],
    ) -> Result<AppleStylePropertiesFacts> {
        apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf())
            .semantic_style_properties_facts(metadata, expected_style_data)
    }

    /// Convert a ProXDR source into a Rust-assembled Photographic Styles
    /// graph. The Apple adapter is restricted to Vision/ImageIO primitives;
    /// Rust owns the resource policy, metadata, graph, validation, and
    /// atomic publication transaction.
    #[cfg(target_os = "macos")]
    pub fn convert_apple_photographic_styles_file(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        output: impl AsRef<Path>,
    ) -> Result<PhotographicStylesFileReceipt> {
        apple_styles::convert_file(self, executable, source, output)
    }

    /// Encode one SDR/HDR pair with Core Image's gain-map calculation.
    ///
    /// This is the opt-in measurement primitive. It does not publish a Styles
    /// graph and it does not replace the default product encoder.
    #[cfg(target_os = "macos")]
    pub fn measure_system_heif_hdr_pair(
        &self,
        executable: impl AsRef<Path>,
        sdr_linear: &[f32],
        hdr_linear: &[f32],
        width: u32,
        height: u32,
        output: impl AsRef<Path>,
    ) -> Result<SystemHeifHdrReport> {
        system_heif_hdr::measure_system_heif_hdr_pair(
            executable.as_ref(),
            sdr_linear,
            hdr_linear,
            width,
            height,
            output.as_ref(),
        )
    }

    #[cfg(target_os = "macos")]
    pub fn apple_write_auxiliary_payloads(
        &self,
        executable: impl AsRef<Path>,
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        payloads: &[xdremux_engine::AppleAuxiliaryPayload],
    ) -> Result<()> {
        apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf())
            .imageio_write_auxiliary(input.as_ref(), output.as_ref(), payloads)
    }

    #[cfg(target_os = "macos")]
    pub fn apple_portrait_semantic_masks(
        &self,
        executable: impl AsRef<Path>,
        input: impl AsRef<Path>,
        orientation: Option<u32>,
    ) -> Result<
        std::collections::BTreeMap<xdremux_engine::AppleSemanticRole, xdremux_engine::AppleL8Mask>,
    > {
        apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf())
            .vision_semantic_mattes(
                input.as_ref(),
                &xdremux_engine::APPLE_PORTRAIT_SEMANTIC_ROLES,
                orientation,
                None,
            )
    }

    #[cfg(target_os = "macos")]
    pub fn preflight_apple_portrait_source(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
    ) -> Result<ApplePortraitSourcePreflight> {
        let adapter = apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf());
        oppo_portrait::prepare_apple_portrait_source(&adapter, source)
    }

    #[cfg(target_os = "macos")]
    pub fn preflight_apple_portrait_source_with_profile(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        profile: ApplePortraitSemanticProfile,
    ) -> Result<ApplePortraitSourcePreflight> {
        let adapter = apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf());
        oppo_portrait::prepare_apple_portrait_source_with_profile(&adapter, source, profile)
    }

    /// Convert an OPPO Portrait source through one Rust-owned file transaction.
    ///
    /// Rust selects and derives every product artifact, while the Apple
    /// adapter only performs ImageIO encoding/writing and returns factual
    /// consumer observations. All framework output stays in a sibling staging
    /// directory until structural and ImageIO validation both pass.
    #[cfg(target_os = "macos")]
    pub fn convert_apple_portrait_file(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        output: impl AsRef<Path>,
    ) -> Result<ApplePortraitFileReceipt> {
        self.convert_apple_portrait_file_with_profile(
            executable,
            source,
            output,
            ApplePortraitSemanticProfile::Complete,
        )
    }

    #[cfg(target_os = "macos")]
    pub fn convert_apple_portrait_file_with_profile(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        output: impl AsRef<Path>,
        profile: ApplePortraitSemanticProfile,
    ) -> Result<ApplePortraitFileReceipt> {
        let mut timing = apple_profile::StageProfile::new("portrait", "XDREMUX_PORTRAIT_PROFILE");
        let output = output.as_ref();
        let parent = publication_parent(output);
        if !parent.is_dir() {
            return Err(RuntimeError::new(
                "Apple Portrait publication",
                format!("output parent is not a directory: {}", parent.display()),
            ));
        }

        let staging = tempfile::Builder::new()
            .prefix(".xdremux-portrait-")
            .tempdir_in(parent)
            .map_err(|error| RuntimeError::external("Apple Portrait staging", error))?;
        let input_path = staging.path().join("input.heic");
        fs::write(&input_path, source)
            .map_err(|error| RuntimeError::external("Apple Portrait input staging", error))?;
        timing.mark("input_staging");

        let adapter = apple_adapter::AppleAdapterClient::new(executable.as_ref().to_path_buf());
        let source_image_path = staging.path().join("source-image.jpg");
        let carrier_path = staging.path().join("carrier.heic");
        let preflight = oppo_portrait::prepare_staged_apple_portrait_source(
            &adapter,
            source,
            &input_path,
            &source_image_path,
            profile,
            Some((&carrier_path, APPLE_PORTRAIT_BASE_QUALITY)),
        )?;
        timing.mark("source_preflight");
        let expected_gain_map = preflight.gain_map;
        timing.mark("carrier_input");

        // OPPO-native preflight and older adapters do not issue the optional
        // concurrent encode. Encode into the same private staging path.
        if !carrier_path
            .try_exists()
            .map_err(|error| RuntimeError::external("Apple Portrait carrier staging", error))?
        {
            adapter.imageio_encode_source_image(
                &source_image_path,
                &carrier_path,
                APPLE_PORTRAIT_BASE_QUALITY,
            )?;
        }
        timing.mark("carrier_encoding");

        let metadata_carrier_path = staging.path().join("carrier-metadata.heic");
        adapter.imageio_merge_metadata(&carrier_path, &input_path, &metadata_carrier_path)?;
        timing.mark("carrier_metadata");

        // ImageIO returns geometry and pixel format from the ISO Gain Map
        // auxiliary resource itself, so this also verifies that it is exposed.
        let carrier_gain_map = adapter.imageio_gain_map_facts(&metadata_carrier_path)?;
        if carrier_gain_map != expected_gain_map {
            return Err(RuntimeError::new(
                "Apple Portrait Gain Map carrier",
                format!(
                    "ImageIO changed source Gain Map facts from {:?} to {:?}",
                    expected_gain_map, carrier_gain_map
                ),
            ));
        }
        timing.mark("carrier_readback");

        let focus_xmp = make_apple_portrait_focus_xmp(
            preflight.base_width,
            preflight.base_height,
            preflight.focus_region.x,
            preflight.focus_region.y,
            preflight.focus_region.width,
            preflight.focus_region.height,
        )
        .map_err(|error| RuntimeError::external("Apple Portrait Focus XMP", error))?;
        let expected_portrait = preflight.portrait_effects_matte.is_some();
        let expected_hair = preflight.hair_matte.is_some();
        let payloads = preflight.into_auxiliary_payloads()?;
        timing.mark("auxiliary_payloads");
        let assembled_path = staging.path().join("assembled.heic");
        adapter.imageio_write_auxiliary(&metadata_carrier_path, &assembled_path, &payloads)?;
        timing.mark("auxiliary_write");

        let output_path = staging.path().join("validated.heic");
        adapter.imageio_merge_xmp_metadata(&assembled_path, &focus_xmp, &output_path)?;
        timing.mark("focus_metadata");

        let facts = adapter.imageio_auxiliary_facts(&output_path)?;
        let accepted = match profile {
            ApplePortraitSemanticProfile::Complete => facts.satisfies_portrait_editing(),
            ApplePortraitSemanticProfile::OppoNative => {
                facts.satisfies_oppo_native_portrait_resources(expected_portrait, expected_hair)
            }
        };
        if !accepted {
            return Err(RuntimeError::new(
                "Apple Portrait consumer validation",
                format!(
                    "ImageIO did not expose the requested {profile:?} Portrait resource set: {facts:?}"
                ),
            ));
        }
        let bytes = fs::read(&output_path)
            .map_err(|error| RuntimeError::external("Apple Portrait output read", error))?;
        validate_gain_map_structure(&bytes).map_err(|error| {
            RuntimeError::external("Apple Portrait structural validation", error)
        })?;
        timing.mark("final_validation");

        let mut publisher = AtomicFilePublisher::new(output.to_path_buf());
        let published = publisher.publish_bytes(bytes)?;
        timing.mark("publication");
        Ok(ApplePortraitFileReceipt {
            output: published,
            auxiliary: facts,
        })
    }

    pub fn analyze_proxdr(&self, source: &[u8]) -> Result<PreparedProXdr> {
        analyze_proxdr(source)
    }

    pub fn convert_proxdr_bytes<Observe>(
        &self,
        source: &[u8],
        request: ConversionRequest,
        observe: Observe,
    ) -> Result<ByteConversionReceipt>
    where
        Observe: FnMut(ExecutionStage),
    {
        let prepared = self.analyze_proxdr(source)?;
        self.convert_prepared_proxdr_bytes(source, &prepared, request, false, observe)
    }

    fn convert_prepared_proxdr_bytes<Observe>(
        &self,
        source: &[u8],
        prepared: &PreparedProXdr,
        request: ConversionRequest,
        allow_extra_gain_map_worker: bool,
        observe: Observe,
    ) -> Result<ByteConversionReceipt>
    where
        Observe: FnMut(ExecutionStage),
    {
        let capabilities = self.capability_inventory()?;
        let mut builder = ProXdrArtifactBuilder {
            source,
            prepared,
            jpeg: &self.jpeg,
            heif: &self.heif,
            allow_extra_gain_map_worker,
        };
        let mut validator = IsoGainMapValidator {
            expected_gain_map: Some(planned_gain_map_metadata(prepared)?),
        };
        let mut publisher = MemoryPublisher;
        let receipt = execute_conversion(
            &prepared.analysis,
            request,
            &capabilities,
            &mut builder,
            &mut validator,
            &mut publisher,
            observe,
        )
        .map_err(runtime_execution_error)?;
        Ok(ByteConversionReceipt {
            plan: receipt.plan,
            bytes: receipt.published,
        })
    }

    pub fn convert_proxdr_file<Observe>(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        request: ConversionRequest,
        observe: Observe,
    ) -> Result<FileConversionReceipt>
    where
        Observe: FnMut(ExecutionStage),
    {
        validate_still_output_path(output.as_ref())?;
        let prepared = self.analyze_proxdr(source)?;
        let capabilities = self.capability_inventory()?;
        let mut builder = ProXdrArtifactBuilder {
            source,
            prepared: &prepared,
            jpeg: &self.jpeg,
            heif: &self.heif,
            allow_extra_gain_map_worker: false,
        };
        let mut validator = IsoGainMapValidator {
            expected_gain_map: Some(planned_gain_map_metadata(&prepared)?),
        };
        let mut publisher = AtomicFilePublisher::new(output.as_ref().to_path_buf());
        let receipt = execute_conversion(
            &prepared.analysis,
            request,
            &capabilities,
            &mut builder,
            &mut validator,
            &mut publisher,
            observe,
        )
        .map_err(runtime_execution_error)?;
        Ok(FileConversionReceipt {
            plan: receipt.plan,
            output: receipt.published,
        })
    }

    /// Convert a standalone ISO dual-layer HEIF in memory.
    ///
    /// HEIF output preserves the compressed base, Gain Map resources and exact
    /// tone-map payload. A JPEG destination quantizes and re-encodes samples.
    pub fn convert_iso_heif_bytes<Observe>(
        &self,
        source: &[u8],
        request: ConversionRequest,
        observe: Observe,
    ) -> Result<ByteConversionReceipt>
    where
        Observe: FnMut(ExecutionStage),
    {
        let prepared = analyze_iso_heif(source)?;
        let analysis = iso_heif_analysis(&prepared)?;
        let capabilities = self.capability_inventory()?;
        let mut builder = IsoHeifArtifactBuilder {
            source,
            prepared: &prepared,
            heif: &self.heif,
        };
        let mut validator = IsoGainMapValidator {
            expected_gain_map: Some(prepared.semantics.metadata.clone()),
        };
        let mut publisher = MemoryPublisher;
        let receipt = execute_conversion(
            &analysis,
            request,
            &capabilities,
            &mut builder,
            &mut validator,
            &mut publisher,
            observe,
        )
        .map_err(runtime_execution_error)?;
        Ok(ByteConversionReceipt {
            plan: receipt.plan,
            bytes: receipt.published,
        })
    }

    /// Convert a standalone ISO dual-layer HEIF to a file.
    pub fn convert_iso_heif_file<Observe>(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        request: ConversionRequest,
        observe: Observe,
    ) -> Result<FileConversionReceipt>
    where
        Observe: FnMut(ExecutionStage),
    {
        validate_still_output_path(output.as_ref())?;
        let prepared = analyze_iso_heif(source)?;
        let analysis = iso_heif_analysis(&prepared)?;
        let capabilities = self.capability_inventory()?;
        let mut builder = IsoHeifArtifactBuilder {
            source,
            prepared: &prepared,
            heif: &self.heif,
        };
        let mut validator = IsoGainMapValidator {
            expected_gain_map: Some(prepared.semantics.metadata.clone()),
        };
        let mut publisher = AtomicFilePublisher::new(output.as_ref().to_path_buf());
        let receipt = execute_conversion(
            &analysis,
            request,
            &capabilities,
            &mut builder,
            &mut validator,
            &mut publisher,
            observe,
        )
        .map_err(runtime_execution_error)?;
        Ok(FileConversionReceipt {
            plan: receipt.plan,
            output: receipt.published,
        })
    }

    pub fn convert_motion_photo_file(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
    ) -> Result<LivePhotoFileReceipt> {
        live_photo::convert_motion_photo_file(
            &self.jpeg,
            &self.heif,
            source,
            input.as_ref(),
            output.as_ref(),
            xdremux_engine::LivePhotoOutput::Pair,
            None,
        )
    }

    /// Convert a Motion Photo while enforcing product-intent applicability.
    pub fn convert_motion_photo_file_with_request(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        request: ConversionRequest,
    ) -> Result<LivePhotoFileReceipt> {
        self.convert_requested_live_photo(source, input.as_ref(), output.as_ref(), request, None)
    }

    #[cfg(target_os = "macos")]
    pub fn convert_apple_live_styles_file(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        request: ConversionRequest,
    ) -> Result<LivePhotoFileReceipt> {
        self.convert_apple_live_styles_file_with_style(
            executable, source, input, output, request, None,
        )
    }

    #[cfg(target_os = "macos")]
    pub fn convert_apple_live_styles_file_with_style(
        &self,
        executable: impl AsRef<Path>,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        request: ConversionRequest,
        apply_style: Option<xdremux_engine::AppleLiveStyleApplyParams>,
    ) -> Result<LivePhotoFileReceipt> {
        let enrich = |still: &[u8], movie: &[u8]| {
            apple_live_styles::build_pair(self, executable.as_ref(), still, movie, apply_style)
        };
        self.convert_requested_live_photo(
            source,
            input.as_ref(),
            output.as_ref(),
            request,
            Some((
                if apply_style.is_some() {
                    live_photo::StyleMode::Active
                } else {
                    live_photo::StyleMode::Overlay
                },
                &enrich,
            )),
        )
    }

    /// Convert a Motion Photo into a Live Photo with Photographic Styles +
    /// Texture Styles + dynamic semantic mattes purely cross-platform using
    /// `xdremux-infer` and in-process `libheif` + `x265` (with external
    /// `ffmpeg` for video frame decoding). Optionally applies Mode B
    /// (`bypassed = 0`) with reverse Key 1 + StyleDeltaMap when `apply_style`
    /// is provided.
    pub fn convert_portable_live_styles_file(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        request: ConversionRequest,
        options: &PortableStylesOptions,
        apply_style: Option<xdremux_engine::AppleLiveStyleApplyParams>,
    ) -> Result<LivePhotoFileReceipt> {
        let enrich = |still: &[u8], movie: &[u8]| {
            portable_live::build_pair(self, options, still, movie, apply_style)
        };
        self.convert_requested_live_photo(
            source,
            input.as_ref(),
            output.as_ref(),
            request,
            Some((
                if apply_style.is_some() {
                    live_photo::StyleMode::Active
                } else {
                    live_photo::StyleMode::Overlay
                },
                &enrich,
            )),
        )
    }

    fn validate_live_photo_request(&self, request: ConversionRequest, styled: bool) -> Result<()> {
        if request.hdr_profile != HdrExportProfile::Compatible {
            return Err(RuntimeError::new(
                "Motion Photo conversion",
                "explicit HDR profiles apply only to ProXDR still images",
            ));
        }
        if request.requests_oppo_gallery_compatibility() {
            return Err(RuntimeError::new(
                "Motion Photo conversion",
                "OPPO-compatible output applies to ProXDR still images and cannot be combined with Motion Photo conversion",
            ));
        }
        let features = request.apple_features;
        if features.portrait || features.cinematic || features.photographic_styles != styled {
            return Err(RuntimeError::new(
                "Motion Photo conversion",
                "Apple editing intent does not match this Live Photo conversion path",
            ));
        }
        Ok(())
    }

    fn convert_requested_live_photo(
        &self,
        source: &[u8],
        input: &Path,
        output: &Path,
        request: ConversionRequest,
        enrich: Option<live_photo::PairEnricher<'_>>,
    ) -> Result<LivePhotoFileReceipt> {
        self.validate_live_photo_request(request, enrich.is_some())?;
        live_photo::convert_motion_photo_file(
            &self.jpeg,
            &self.heif,
            source,
            input,
            output,
            request.live_photo_output,
            enrich,
        )
    }

    /// Compose and safely publish a single-file Google Motion Photo.
    /// No transcoding or implicit resource loss is permitted.
    pub fn convert_android_motion_photo_file(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        target: xdremux_engine::MotionOutputTarget,
        request: ConversionRequest,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        self.convert_android_motion_photo_file_with_policy(
            source,
            input,
            output,
            target,
            request,
            xdremux_engine::MotionVideoCompatibility::Preserve,
        )
    }

    /// Compose a single-file Google target with explicit video-container policy.
    pub fn convert_android_motion_photo_file_with_policy(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        target: xdremux_engine::MotionOutputTarget,
        request: ConversionRequest,
        compatibility: xdremux_engine::MotionVideoCompatibility,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        self.convert_android_motion_photo_file_with_carry(
            source,
            input,
            output,
            target,
            request,
            compatibility,
            VendorMetadataCarry::legacy(),
        )
    }

    /// Public Motion Photo output, plus vendor attributes copied from the source.
    #[allow(clippy::too_many_arguments)]
    pub fn convert_android_motion_photo_file_with_carry(
        &self,
        source: &[u8],
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        target: xdremux_engine::MotionOutputTarget,
        request: ConversionRequest,
        compatibility: xdremux_engine::MotionVideoCompatibility,
        carry: VendorMetadataCarry,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        self.validate_android_motion_request(request)?;
        android_motion_photo::convert_android_motion_photo_file_with_policy(
            source,
            input.as_ref(),
            output.as_ref(),
            target,
            compatibility,
            carry,
        )
    }

    /// Keep an existing OpenHarmony HEIC motion file, or stop without writing.
    pub fn convert_huawei_harmony_file(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        compatibility: xdremux_engine::MotionVideoCompatibility,
        carry: VendorMetadataCarry,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        android_motion_photo::convert_huawei_harmony_file(
            source,
            output.as_ref(),
            compatibility,
            carry,
        )
    }

    /// Convert a verified Apple HEIC+MOV pair directly into a Google HEIC file.
    /// The two inputs must share Apple pairing identity and exact presentation time.
    pub fn convert_android_motion_photo_pair_file(
        &self,
        pair: AndroidMotionPhotoPairSource<'_>,
        output: impl AsRef<Path>,
        target: xdremux_engine::MotionOutputTarget,
        request: ConversionRequest,
        compatibility: xdremux_engine::MotionVideoCompatibility,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        self.convert_android_motion_photo_pair_file_with_carry(
            pair,
            output,
            target,
            request,
            compatibility,
            VendorMetadataCarry::legacy(),
        )
    }

    /// Apple pair input with the same vendor-metadata policy as a single file.
    pub fn convert_android_motion_photo_pair_file_with_carry(
        &self,
        pair: AndroidMotionPhotoPairSource<'_>,
        output: impl AsRef<Path>,
        target: xdremux_engine::MotionOutputTarget,
        request: ConversionRequest,
        compatibility: xdremux_engine::MotionVideoCompatibility,
        carry: VendorMetadataCarry,
    ) -> Result<AndroidMotionPhotoFileReceipt> {
        self.validate_android_motion_request(request)?;
        android_motion_photo::convert_android_motion_photo_pair_file(
            pair.still,
            pair.movie,
            pair.still_path,
            pair.movie_path,
            output.as_ref(),
            target,
            compatibility,
            carry,
        )
    }

    fn validate_android_motion_request(&self, request: ConversionRequest) -> Result<()> {
        if request.hdr_profile != HdrExportProfile::Compatible
            || request.requests_oppo_gallery_compatibility()
            || request.apple_features.any()
            || request.live_photo_output != xdremux_engine::LivePhotoOutput::Pair
        {
            return Err(RuntimeError::new(
                "Android Motion Photo conversion",
                "HDR export profiles, OPPO output intent, Apple editing features and Apple PVT packaging do not apply to Google Motion Photo output",
            ));
        }
        Ok(())
    }

    /// Publish a Rust-assembled Photographic Styles graph as one atomic file.
    ///
    /// Product policy and all style resources are prepared by the caller's
    /// Rust engine path. This runtime operation owns the final graph assembly
    /// and publication boundary; it never invokes a second product pipeline
    /// or a subprocess for product policy.
    pub fn assemble_photographic_styles_file(
        &self,
        source: &[u8],
        output: impl AsRef<Path>,
        assembly: &PhotographicStylesAssembly<'_>,
    ) -> Result<PhotographicStylesFileReceipt> {
        let bytes = assemble_photographic_styles_heif(source, assembly)
            .map_err(|error| RuntimeError::external("Rust Photographic Styles assembly", error))?;
        let mut publisher = AtomicFilePublisher::new(output.as_ref().to_path_buf());
        let published = publisher.publish_bytes(bytes)?;
        Ok(PhotographicStylesFileReceipt { output: published })
    }
}

pub fn analyze_proxdr(source: &[u8]) -> Result<PreparedProXdr> {
    let extracted = extract(source)
        .map_err(|error| RuntimeError::external("ProXDR container analysis", error))?;
    let frame = probe_jpeg_frame_profile(&extracted.mask_jpeg_data)
        .map_err(|error| RuntimeError::external("private Gain Map JPEG profile", error))?;
    let gain_map = gain_map_source_profile_from_jpeg(&frame)
        .map_err(|error| RuntimeError::external("Gain Map source profile", error))?;
    let scale = resolve(&extracted.meta_floats, hdr_extraction_mode(extracted.mode))
        .map_err(|error| RuntimeError::external("HDR scale resolution", error))?;
    let body = standard_heif_body(source, extracted.manifest_info.extension_start)?;
    let hdr_metadata = xdremux_heif::extract_hdr_metadata(body)
        .map_err(|error| RuntimeError::external("source HDR metadata", error))?;
    let analysis = ConversionAnalysis {
        gain_map,
        hdr_metadata: xdremux_engine::SourceHdrMetadataFacts {
            static_metadata: hdr_metadata.static_metadata.clone(),
            registered_metadata: hdr_metadata.registered_metadata.clone(),
        },
    };
    Ok(PreparedProXdr {
        analysis,
        extracted,
        scale,
        hdr_metadata,
    })
}

/// Read the facts of a standalone ISO dual-layer HEIF.
///
/// The file must carry a canonical `tmap` graph that describes the primary
/// image. Vendor extension bytes stay opaque and are preserved by assembly.
pub fn analyze_iso_heif(source: &[u8]) -> Result<PreparedIsoHeif> {
    let semantics = xdremux_heif::validate_gain_map_semantics(source)
        .map_err(|error| RuntimeError::external("ISO HDR HEIF analysis", error))?;
    let tmap_payload = xdremux_heif::derived_tmap_payload(source)
        .map_err(|error| RuntimeError::external("ISO HDR HEIF tone map", error))?;
    let hdr_metadata = xdremux_heif::extract_hdr_metadata(source)
        .map_err(|error| RuntimeError::external("ISO HDR HEIF metadata", error))?;
    Ok(PreparedIsoHeif {
        semantics,
        tmap_payload,
        hdr_metadata,
    })
}

fn iso_heif_analysis(prepared: &PreparedIsoHeif) -> Result<ConversionAnalysis> {
    let structure = &prepared.semantics.structure;
    let configuration = xdremux_format::HevcDecoderConfigurationProfile {
        general_profile_idc: structure.general_profile_idc,
        chroma_sampling: structure.chroma_sampling,
        luma_bit_depth: structure.luma_bit_depth,
        chroma_bit_depth: structure.chroma_bit_depth,
    };
    let gain_map = xdremux_engine::gain_map_source_profile_from_hevc(
        structure.width,
        structure.height,
        structure.channel_count,
        configuration,
    )
    .map_err(|error| RuntimeError::external("ISO HDR HEIF Gain Map profile", error))?;
    Ok(ConversionAnalysis {
        gain_map,
        hdr_metadata: xdremux_engine::SourceHdrMetadataFacts {
            static_metadata: prepared.hdr_metadata.static_metadata.clone(),
            registered_metadata: prepared.hdr_metadata.registered_metadata.clone(),
        },
    })
}

fn hdr_extraction_mode(mode: ContainerExtractionMode) -> HdrExtractionMode {
    match mode {
        ContainerExtractionMode::Lhdr => HdrExtractionMode::Lhdr,
        ContainerExtractionMode::Uhdr => HdrExtractionMode::Uhdr,
    }
}

fn runtime_execution_error(
    error: ExecutionError<RuntimeError, RuntimeError, RuntimeError>,
) -> RuntimeError {
    RuntimeError::external("conversion execution", error)
}

/// Float view of the Gain Map operation that both output containers describe.
fn gain_map_info_floats(prepared: &PreparedProXdr) -> Vec<f64> {
    match prepared.extracted.mode {
        ContainerExtractionMode::Uhdr => prepared.extracted.meta_floats.clone(),
        ContainerExtractionMode::Lhdr => {
            make_private_gain_map_info_floats(&prepared.scale).to_vec()
        }
    }
}

/// Gain Map operation metadata that a conversion must declare.
fn planned_gain_map_metadata(
    prepared: &PreparedProXdr,
) -> Result<xdremux_metadata::UltraHdrGainMapMetadata> {
    let floats = gain_map_info_floats(prepared);
    let tmap = make_apple_tmap_payload(&floats)
        .map_err(|error| RuntimeError::external("ISO Gain Map tmap", error))?;
    xdremux_metadata::parse_heif_tmap_metadata(&tmap)
        .map_err(|error| RuntimeError::external("ISO Gain Map metadata", error))
}

/// Build a two-image JPEG from a preserved HEIF body and Gain Map samples.
///
/// The base image keeps its ICC profile and Exif payload. Orientation must be
/// identity so the single Exif payload stays true for both images.
fn build_jpeg_artifact(
    heif: &LibHeifProvider,
    body: &[u8],
    raster: &Raster8,
    metadata: &xdremux_metadata::UltraHdrGainMapMetadata,
    plan: &ConversionPlan,
) -> Result<Vec<u8>> {
    if !plan.registered_jpeg_metadata
        && plan
            .hdr_metadata
            .registered_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.has_enabled_mapping())
    {
        return Err(RuntimeError::new("JPEG output", "enabled source mappings require --jpeg-registered-metadata so their rendering instructions are retained"));
    }
    let geometry = xdremux_heif::primary_coded_geometry(body)
        .map_err(|error| RuntimeError::external("JPEG output geometry", error))?;
    if geometry.quarter_turns_ccw != 0 || geometry.mirror_axis.is_some() {
        return Err(RuntimeError::new(
            "JPEG output",
            "JPEG output requires identity orientation; the source declares a rotation or mirror",
        ));
    }
    let base_icc = xdremux_heif::primary_icc_profile(body)
        .map_err(|error| RuntimeError::external("JPEG base ICC", error))?;
    if base_icc.is_none()
        && xdremux_heif::primary_sdr_color_space(body)
            .map_err(|error| RuntimeError::external("JPEG base color", error))?
            != xdremux_metadata::SdrColorSpace::Srgb
    {
        return Err(RuntimeError::new(
            "JPEG output",
            "a non-sRGB base requires a source ICC profile, which the source does not carry",
        ));
    }
    let exif_tiff = xdremux_format::heif_exif_tiff(body)
        .map_err(|error| RuntimeError::external("JPEG Exif", error))?;
    if let Some(tiff) = &exif_tiff {
        let orientation = xdremux_format::exif::parse_heif_exif_orientation(tiff)
            .map_err(|error| RuntimeError::external("JPEG Exif orientation", error))?;
        if orientation != xdremux_format::Orientation::Normal {
            return Err(RuntimeError::new(
                "JPEG output",
                "JPEG output requires a normal Exif orientation",
            ));
        }
    }
    let enhanced = if plan.registered_jpeg_metadata {
        Some(
            plan.hdr_metadata
                .registered_metadata
                .as_ref()
                .ok_or_else(|| {
                    RuntimeError::new(
                        "registered APP8 payload",
                        "the source has no registered enhanced metadata to preserve",
                    )
                })?
                .to_app8_payload()
                .map_err(|error| RuntimeError::external("registered APP8 payload", error))?,
        )
    } else {
        None
    };
    let registered = enhanced
        .as_deref()
        .map(|enhanced| jpeg_export::RegisteredJpegCarriers { enhanced });
    jpeg_export::build_dual_layer_jpeg(
        heif,
        body,
        raster,
        metadata,
        base_icc.as_deref(),
        exif_tiff.as_deref(),
        registered.as_ref(),
    )
}

/// Assemble an ISO gain-map HEIF from encoded Gain Map tiles.
///
/// The caller keeps the source body, the tone-map payload and the XMP payload;
/// this function owns only the container assembly.
fn assemble_heif(
    body: &[u8],
    encoded: &xdremux_codec::EncodedGainMapTiles,
    tmap_payload: &[u8],
    xmp_payload: &[u8],
    plan: &ConversionPlan,
) -> Result<Vec<u8>> {
    let tiles = encoded
        .tiles
        .iter()
        .map(|tile| GainMapTile {
            payload: &tile.payload,
            width: tile.width,
            height: tile.height,
        })
        .collect::<Vec<_>>();
    let gain_map = DirectHevcGainMap {
        gain_map_width: encoded.gain_map_width,
        gain_map_height: encoded.gain_map_height,
        tile_width: encoded.tile_width,
        tile_height: encoded.tile_height,
        tiles: &tiles,
        hvcc: &encoded.hvcc,
        profile: HeifGainMapEncodeProfile {
            channels: match encoded.profile.channels {
                GainMapChannels::Mono => HeifGainMapChannels::Mono,
                GainMapChannels::Rgb => HeifGainMapChannels::Rgb,
            },
            chroma: encoded.profile.layout.chroma,
            luma_bit_depth: encoded.profile.layout.luma_bit_depth,
            chroma_bit_depth: encoded.profile.layout.chroma_bit_depth,
        },
    };
    assemble_direct_heif(body, gain_map, tmap_payload, xmp_payload, plan)
}

fn assemble_direct_heif(
    body: &[u8],
    gain_map: DirectHevcGainMap<'_>,
    tmap_payload: &[u8],
    xmp_payload: &[u8],
    plan: &ConversionPlan,
) -> Result<Vec<u8>> {
    let hdr_metadata =
        (!plan.hdr_metadata.is_empty()).then_some(xdremux_heif::HdrMetadataAssembly {
            static_metadata: &plan.hdr_metadata.static_metadata,
            registered_metadata: plan.hdr_metadata.registered_metadata.as_ref(),
        });
    assemble_iso_gain_map_heif(
        body,
        &IsoGainMapAssembly {
            profile: hdr_profile_transfer(plan.hdr_profile)
                .map(|transfer| xdremux_heif::HdrGainMapProfile { transfer }),
            alternate_icc: None,
            gain_map,
            tmap_payload,
            xmp_payload,
            hdr_metadata,
        },
    )
    .map_err(|error| RuntimeError::external("native Rust HEIF assembly", error))
}

/// Convert a decoded Gain Map back to the eight-bit raster that the tile
/// encoder accepts. The decoder already normalized by the actual bit depth.
fn normalized_raster_to_raster8(raster: &xdremux_codec::NormalizedRaster) -> Result<Raster8> {
    let channels = match raster.channels {
        1 => 1usize,
        3 => 3usize,
        count => {
            return Err(RuntimeError::new(
                "ISO HDR HEIF Gain Map decode",
                format!("the Gain Map decodes to {count} components"),
            ))
        }
    };
    let width = usize::try_from(raster.width)
        .map_err(|_| RuntimeError::new("ISO HDR HEIF Gain Map decode", "width exceeds usize"))?;
    let height = usize::try_from(raster.height)
        .map_err(|_| RuntimeError::new("ISO HDR HEIF Gain Map decode", "height exceeds usize"))?;
    let row_bytes = width
        .checked_mul(channels)
        .ok_or_else(|| RuntimeError::new("ISO HDR HEIF Gain Map decode", "row length overflows"))?;
    let expected = row_bytes.checked_mul(height).ok_or_else(|| {
        RuntimeError::new("ISO HDR HEIF Gain Map decode", "sample count overflows")
    })?;
    if raster.samples.len() != expected {
        return Err(RuntimeError::new(
            "ISO HDR HEIF Gain Map decode",
            "decoded samples do not match the Gain Map geometry",
        ));
    }
    let mut data = Vec::with_capacity(expected);
    for value in &raster.samples {
        if !value.is_finite() {
            return Err(RuntimeError::new(
                "ISO HDR HEIF Gain Map decode",
                "the Gain Map contains a non-finite sample",
            ));
        }
        data.push((value.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    Raster8::new(
        raster.width,
        raster.height,
        row_bytes,
        match channels {
            1 => RasterPixelFormat::Mono8,
            _ => RasterPixelFormat::Rgb8,
        },
        data,
    )
    .map_err(|error| RuntimeError::external("ISO HDR HEIF Gain Map raster", error))
}

struct IsoHeifArtifactBuilder<'a> {
    source: &'a [u8],
    prepared: &'a PreparedIsoHeif,
    heif: &'a LibHeifProvider,
}

impl ArtifactBuilder for IsoHeifArtifactBuilder<'_> {
    type Artifact = Vec<u8>;
    type Error = RuntimeError;

    fn build_artifact(&mut self, plan: &ConversionPlan) -> Result<Self::Artifact> {
        if plan.output == xdremux_engine::OutputIntent::OppoGallery {
            return Err(RuntimeError::new(
                "ISO HDR HEIF conversion",
                "OPPO Gallery compatibility requires a ProXDR source",
            ));
        }
        if plan.container == OutputContainer::Jpeg {
            let structure = &self.prepared.semantics.structure;
            let decoded = self
                .heif
                .decode_coded_item_normalized(
                    self.source,
                    structure.gain_map_item_id,
                    structure.channel_count,
                )
                .map_err(|error| RuntimeError::external("ISO HDR HEIF Gain Map decode", error))?;
            let raster = normalized_raster_to_raster8(&decoded)?;
            // A two-image JPEG has no alternate ICC, so the gain operation must
            // already run in the base application space.
            if !self.prepared.semantics.metadata.use_base_color_space {
                return Err(RuntimeError::new(
                    "ISO HDR HEIF conversion",
                    "JPEG output cannot declare the source's alternate application space",
                ));
            }
            return build_jpeg_artifact(
                self.heif,
                self.source,
                &raster,
                &self.prepared.semantics.metadata,
                plan,
            );
        }
        // The compatible layout declares BT.2020 PQ. A source that declares a
        // different alternate encoding must select a matching profile instead
        // of being relabeled.
        let compatible_output = xdremux_heif::HdrOutputColor::Nclx {
            primaries: 9,
            transfer: 16,
            matrix: 9,
            full_range: true,
        };
        if plan.hdr_profile == HdrExportProfile::Compatible
            && self.prepared.semantics.output_color != compatible_output
        {
            return Err(RuntimeError::new(
                "ISO HDR HEIF conversion",
                "the compatible layout declares BT.2020 PQ; select --hdr-profile bt2020-pq or bt2020-hlg for this source",
            ));
        }
        if (!self.prepared.semantics.metadata.use_base_color_space
            || self
                .prepared
                .hdr_metadata
                .registered_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.has_enabled_mapping()))
            && !matches!(
                self.prepared.semantics.output_color,
                xdremux_heif::HdrOutputColor::Nclx { primaries: 9, .. }
            )
        {
            return Err(RuntimeError::new("ISO HDR HEIF conversion", "a BT.2020 output cannot relabel the source's alternate Gain Map application primaries"));
        }
        let resources = xdremux_heif::extract_gain_map_hevc_resources(self.source)
            .map_err(|error| RuntimeError::external("HEVC Gain Map resource extraction", error))?;
        let tiles = resources
            .tiles
            .iter()
            .map(|payload| GainMapTile {
                payload,
                width: resources.tile_width,
                height: resources.tile_height,
            })
            .collect::<Vec<_>>();
        let gain_map = DirectHevcGainMap {
            gain_map_width: resources.width,
            gain_map_height: resources.height,
            tile_width: resources.tile_width,
            tile_height: resources.tile_height,
            tiles: &tiles,
            hvcc: &resources.hvcc,
            profile: resources.profile,
        };
        let xmp_payload = self
            .prepared
            .semantics
            .metadata
            .to_hdrgm_xmp()
            .map_err(|error| RuntimeError::external("ISO Gain Map XMP", error))?;
        let output = assemble_direct_heif(
            self.source,
            gain_map,
            &self.prepared.tmap_payload,
            &xmp_payload,
            plan,
        )?;
        let published = xdremux_heif::extract_gain_map_hevc_resources(&output)
            .map_err(|error| RuntimeError::external("HEVC Gain Map resource readback", error))?;
        if published != resources {
            return Err(RuntimeError::new(
                "HEVC Gain Map preservation",
                "the final file changed the source compressed Gain Map resources",
            ));
        }
        Ok(output)
    }
}

struct ProXdrArtifactBuilder<'a> {
    source: &'a [u8],
    prepared: &'a PreparedProXdr,
    jpeg: &'a ZuneJpegProvider,
    heif: &'a LibHeifProvider,
    allow_extra_gain_map_worker: bool,
}

impl ArtifactBuilder for ProXdrArtifactBuilder<'_> {
    type Artifact = Vec<u8>;
    type Error = RuntimeError;

    fn build_artifact(&mut self, plan: &ConversionPlan) -> Result<Self::Artifact> {
        let transfer = hdr_profile_transfer(plan.hdr_profile);
        let body = standard_heif_body(
            self.source,
            self.prepared.extracted.manifest_info.extension_start,
        )?;
        if transfer.is_some() {
            xdremux_heif::primary_sdr_color_space(body)
                .map_err(|e| RuntimeError::external("HDR profile source color", e))?;
        }
        let decoded = self
            .jpeg
            .decode_raster(&JpegRasterDecodeRequest {
                data: self.prepared.extracted.mask_jpeg_data.clone(),
                format: match self.prepared.analysis.gain_map.channels {
                    GainMapChannels::Mono => RasterPixelFormat::Mono8,
                    GainMapChannels::Rgb => RasterPixelFormat::Rgb8,
                },
            })
            .map_err(|error| RuntimeError::external("private Gain Map JPEG decode", error))?;
        let raster = self.normalized_gain_map_raster(decoded, plan)?;
        if plan.container == OutputContainer::Jpeg {
            return self.build_jpeg_artifact(body, &raster, plan);
        }
        let request = GainMapTileEncodeRequest::reference_compatible(raster, plan.gain_map_target);
        let encoded = if self.allow_extra_gain_map_worker {
            self.heif.encode_gain_map_tiles_with_extra_worker(&request)
        } else {
            self.heif.encode_gain_map_tiles(&request)
        }
        .map_err(|error| RuntimeError::external("HEVC Gain Map encode", error))?;

        let info_floats = gain_map_info_floats(self.prepared);
        let tmap_payload = make_apple_tmap_payload(&info_floats)
            .map_err(|error| RuntimeError::external("ISO Gain Map tmap", error))?;
        let xmp_payload = make_hdrgm_xmp(&info_floats)
            .map_err(|error| RuntimeError::external("ISO Gain Map XMP", error))?;

        let body = standard_heif_body(
            self.source,
            self.prepared.extracted.manifest_info.extension_start,
        )?;
        let mut output = assemble_heif(body, &encoded, &tmap_payload, &xmp_payload, plan)?;
        let tail = oppo_tail::build_tail(self.source, &self.prepared.extracted, plan.output)?;
        output.extend_from_slice(&tail);
        Ok(output)
    }
}

impl ProXdrArtifactBuilder<'_> {
    /// Build the two-image JPEG from the preserved HEIF body and the decoded
    /// Gain Map samples.
    fn build_jpeg_artifact(
        &self,
        body: &[u8],
        raster: &Raster8,
        plan: &ConversionPlan,
    ) -> Result<Vec<u8>> {
        let metadata = planned_gain_map_metadata(self.prepared)?;
        build_jpeg_artifact(self.heif, body, raster, &metadata, plan)
    }

    fn normalized_gain_map_raster(
        &self,
        decoded: Raster8,
        plan: &ConversionPlan,
    ) -> Result<Raster8> {
        let normalized = match self.prepared.extracted.mode {
            ContainerExtractionMode::Uhdr => decoded,
            ContainerExtractionMode::Lhdr => {
                if decoded.format != RasterPixelFormat::Mono8 {
                    return Err(RuntimeError::new(
                        "LHDR reconstruction",
                        "LHDR private mask did not decode as monochrome",
                    ));
                }
                let mask = GainMapRaster {
                    width: usize::try_from(decoded.width).map_err(|_| {
                        RuntimeError::new("LHDR reconstruction", "width exceeds usize")
                    })?,
                    height: usize::try_from(decoded.height).map_err(|_| {
                        RuntimeError::new("LHDR reconstruction", "height exceeds usize")
                    })?,
                    bytes_per_row: decoded.bytes_per_row,
                    channel_count: 1,
                    data: decoded.data,
                };
                let (gain_map, _) = reconstruct_gain_map(
                    &mask,
                    &self.prepared.scale,
                    &self.prepared.extracted.meta_floats,
                )
                .map_err(|error| RuntimeError::external("LHDR Gain Map reconstruction", error))?;
                Raster8::new(
                    u32::try_from(gain_map.width).map_err(|_| {
                        RuntimeError::new("LHDR reconstruction", "width exceeds u32")
                    })?,
                    u32::try_from(gain_map.height).map_err(|_| {
                        RuntimeError::new("LHDR reconstruction", "height exceeds u32")
                    })?,
                    gain_map.bytes_per_row,
                    RasterPixelFormat::Mono8,
                    gain_map.data,
                )
                .map_err(|error| RuntimeError::external("LHDR normalized raster", error))?
            }
        };
        conform_raster_channels(normalized, plan.gain_map_target.channels)
    }
}

fn conform_raster_channels(raster: Raster8, target: GainMapChannels) -> Result<Raster8> {
    match (raster.format, target) {
        (RasterPixelFormat::Mono8, GainMapChannels::Mono)
        | (RasterPixelFormat::Rgb8, GainMapChannels::Rgb) => Ok(raster),
        (RasterPixelFormat::Mono8, GainMapChannels::Rgb) => replicate_mono_to_rgb(raster),
        (RasterPixelFormat::Rgb8, GainMapChannels::Mono) => Err(RuntimeError::new(
            "Gain Map channel conformance",
            "refusing to collapse an RGB Gain Map into monochrome",
        )),
    }
}

fn replicate_mono_to_rgb(raster: Raster8) -> Result<Raster8> {
    raster
        .validate()
        .map_err(|error| RuntimeError::external("Gain Map channel conformance", error))?;
    if raster.format != RasterPixelFormat::Mono8 {
        return Err(RuntimeError::new(
            "Gain Map channel conformance",
            "replication requires a monochrome raster",
        ));
    }
    let width = usize::try_from(raster.width)
        .map_err(|_| RuntimeError::new("Gain Map channel conformance", "width exceeds usize"))?;
    let height = usize::try_from(raster.height)
        .map_err(|_| RuntimeError::new("Gain Map channel conformance", "height exceeds usize"))?;
    let row_bytes = width.checked_mul(3).ok_or_else(|| {
        RuntimeError::new("Gain Map channel conformance", "RGB row size overflows")
    })?;
    let mut data = vec![
        0_u8;
        row_bytes.checked_mul(height).ok_or_else(|| {
            RuntimeError::new("Gain Map channel conformance", "RGB raster size overflows")
        })?
    ];
    for y in 0..height {
        let source_row = y.checked_mul(raster.bytes_per_row).ok_or_else(|| {
            RuntimeError::new("Gain Map channel conformance", "source row overflows")
        })?;
        let output_row = y.checked_mul(row_bytes).ok_or_else(|| {
            RuntimeError::new("Gain Map channel conformance", "output row overflows")
        })?;
        for x in 0..width {
            let value = raster.data[source_row + x];
            let output = output_row + x * 3;
            data[output] = value;
            data[output + 1] = value;
            data[output + 2] = value;
        }
    }
    Raster8::new(
        raster.width,
        raster.height,
        row_bytes,
        RasterPixelFormat::Rgb8,
        data,
    )
    .map_err(|error| RuntimeError::external("Gain Map channel conformance", error))
}

fn standard_heif_body(source: &[u8], extension_start: usize) -> Result<&[u8]> {
    if extension_start == 0 || extension_start > source.len() {
        return Err(RuntimeError::new(
            "source HEIF boundary",
            format!(
                "parsed extension start {extension_start} is outside input length {}",
                source.len()
            ),
        ));
    }
    source.get(..extension_start).ok_or_else(|| {
        RuntimeError::new(
            "source HEIF boundary",
            "parsed extension boundary could not be sliced from input",
        )
    })
}

struct IsoGainMapValidator {
    /// Gain Map operation the published file must declare.
    expected_gain_map: Option<xdremux_metadata::UltraHdrGainMapMetadata>,
}

impl ArtifactValidator<Vec<u8>> for IsoGainMapValidator {
    type Error = RuntimeError;

    fn validate_artifact(&mut self, plan: &ConversionPlan, artifact: &Vec<u8>) -> Result<()> {
        if plan.container == OutputContainer::Jpeg {
            let expected = self.expected_gain_map.as_ref().ok_or_else(|| {
                RuntimeError::new(
                    "dual-layer JPEG validation",
                    "the conversion has no planned Gain Map operation",
                )
            })?;
            return validate_dual_layer_jpeg_artifact(expected, plan, artifact);
        }
        if let Some(transfer) = hdr_profile_transfer(plan.hdr_profile) {
            xdremux_heif::validate_hdr_gain_map_profile(artifact, transfer)
                .map(|_| ())
                .map_err(|e| RuntimeError::external("HDR profile validation", e))?;
        } else {
            validate_gain_map_structure(artifact)
                .map(|_| ())
                .map_err(|error| RuntimeError::external("ISO Gain Map validation", error))?;
        }
        verify_published_hdr_metadata(plan, artifact)
    }
}

/// Compare the numeric Gain Map operation values of two declarations.
fn same_gain_map_values(
    observed: &xdremux_metadata::UltraHdrGainMapMetadata,
    expected: &xdremux_metadata::UltraHdrGainMapMetadata,
) -> bool {
    observed.gain_map_min == expected.gain_map_min
        && observed.gain_map_max == expected.gain_map_max
        && observed.gamma == expected.gamma
        && observed.offset_sdr == expected.offset_sdr
        && observed.offset_hdr == expected.offset_hdr
        && observed.hdr_capacity_min == expected.hdr_capacity_min
        && observed.hdr_capacity_max == expected.hdr_capacity_max
        && observed.channel_count == expected.channel_count
}

/// Read the published two-image JPEG back: carriers, metadata and both decodes.
fn validate_dual_layer_jpeg_artifact(
    expected: &xdremux_metadata::UltraHdrGainMapMetadata,
    plan: &ConversionPlan,
    artifact: &[u8],
) -> Result<()> {
    let index = xdremux_format::dual_jpeg::index_dual_layer_jpeg(artifact)
        .map_err(|error| RuntimeError::external("dual-layer JPEG validation", error))?;
    if !index.base_has_iso_declaration || !index.gain_map_has_iso_parameters {
        return Err(RuntimeError::new(
            "dual-layer JPEG validation",
            "the published file does not declare the ISO 21496-1 carriers",
        ));
    }
    let (registered_base, registered_enhanced) =
        validation::read_registered_jpeg_carriers(artifact, &index)?;
    if registered_base != plan.registered_jpeg_metadata {
        return Err(RuntimeError::new(
            "dual-layer JPEG validation",
            "the registered APP8 base declaration disagrees with the conversion plan",
        ));
    }
    let expected_enhanced = plan
        .registered_jpeg_metadata
        .then_some(plan.hdr_metadata.registered_metadata.clone())
        .flatten();
    if registered_enhanced != expected_enhanced {
        return Err(RuntimeError::new(
            "dual-layer JPEG validation",
            "the registered APP8 enhanced metadata does not match the source",
        ));
    }
    let gain_bytes = artifact
        .get(index.gain_map.range.clone())
        .ok_or_else(|| RuntimeError::new("dual-layer JPEG validation", "gain-map range"))?;
    let observed = xdremux_metadata::parse_ultrahdr_gain_map_metadata(gain_bytes)
        .map_err(|error| RuntimeError::external("dual-layer JPEG metadata", error))?
        .ok_or_else(|| {
            RuntimeError::new(
                "dual-layer JPEG validation",
                "the published gain-map image declares no metadata",
            )
        })?;
    if !same_gain_map_values(&observed, expected) {
        return Err(RuntimeError::new(
            "dual-layer JPEG validation",
            "the published gain-map metadata does not match the source operation",
        ));
    }
    if !observed.use_base_color_space {
        return Err(RuntimeError::new(
            "dual-layer JPEG validation",
            "JPEG output must declare the base application space",
        ));
    }
    let decoder = ZuneJpegProvider::new();
    decoder
        .decode_raster(&JpegRasterDecodeRequest {
            data: artifact
                .get(index.base.range.clone())
                .ok_or_else(|| RuntimeError::new("dual-layer JPEG validation", "base image range"))?
                .to_vec(),
            format: RasterPixelFormat::Rgb8,
        })
        .map_err(|error| RuntimeError::external("dual-layer JPEG base decode", error))?;
    let gain_format = match index.gain_map.frame.component_count() {
        1 => RasterPixelFormat::Mono8,
        3 => RasterPixelFormat::Rgb8,
        count => {
            return Err(RuntimeError::new(
                "dual-layer JPEG validation",
                format!("the gain-map image has {count} components"),
            ))
        }
    };
    decoder
        .decode_raster(&JpegRasterDecodeRequest {
            data: gain_bytes.to_vec(),
            format: gain_format,
        })
        .map_err(|error| RuntimeError::external("dual-layer JPEG gain-map decode", error))?;
    Ok(())
}

/// Read the published bytes back and compare their HDR metadata carriers with
/// the plan. A carrier the plan does not declare must not appear, and a
/// declared value must survive unchanged.
fn verify_published_hdr_metadata(plan: &ConversionPlan, artifact: &[u8]) -> Result<()> {
    let observed = xdremux_heif::extract_hdr_metadata(artifact)
        .map_err(|error| RuntimeError::external("published HDR metadata readback", error))?;
    if observed.static_metadata != plan.hdr_metadata.static_metadata {
        return Err(RuntimeError::new(
            "published HDR metadata readback",
            "static HDR metadata in the published file does not match the conversion plan",
        ));
    }
    if observed.registered_metadata != plan.hdr_metadata.registered_metadata {
        return Err(RuntimeError::new(
            "published HDR metadata readback",
            "registered HDR metadata in the published file does not match the conversion plan",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct MemoryPublisher;

impl ArtifactPublisher<Vec<u8>> for MemoryPublisher {
    type Output = Vec<u8>;
    type Error = RuntimeError;

    fn publish_artifact(&mut self, _plan: &ConversionPlan, artifact: Vec<u8>) -> Result<Vec<u8>> {
        Ok(artifact)
    }
}

#[derive(Debug, Clone)]
pub struct AtomicFilePublisher {
    output: PathBuf,
}

impl AtomicFilePublisher {
    pub fn new(output: PathBuf) -> Self {
        Self { output }
    }

    pub fn publish_bytes(&mut self, artifact: Vec<u8>) -> Result<PathBuf> {
        let parent = publication_parent(&self.output);
        if !parent.is_dir() {
            return Err(RuntimeError::new(
                "atomic publication",
                format!("output parent is not a directory: {}", parent.display()),
            ));
        }
        let mut file = AtomicWriteFile::open(&self.output)
            .map_err(|error| RuntimeError::external("atomic publication open", error))?;
        file.write_all(&artifact)
            .map_err(|error| RuntimeError::external("atomic publication write", error))?;
        file.sync_all()
            .map_err(|error| RuntimeError::external("atomic publication sync", error))?;
        file.commit()
            .map_err(|error| RuntimeError::external("atomic publication commit", error))?;
        Ok(self.output.clone())
    }
}

fn check_new_output(output: &Path, extension: &str) -> Result<()> {
    live_photo_package::validate_output_parent(output)?;
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    {
        return Err(RuntimeError::new(
            "portable output",
            format!("expected a .{extension} destination"),
        ));
    }
    if output
        .try_exists()
        .map_err(|e| RuntimeError::external("portable destination", e))?
    {
        return Err(RuntimeError::new(
            "portable output",
            "destination already exists",
        ));
    }
    Ok(())
}

fn publish_new_bytes(output: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let io = |e| RuntimeError::external("portable publication", e);
    let mut file = tempfile::NamedTempFile::new_in(publication_parent(output)).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.as_file().sync_all().map_err(io)?;
    file.persist_noclobber(output).map_err(|e| io(e.error))?;
    Ok(output.to_owned())
}

fn publication_parent(output: &Path) -> &Path {
    match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

impl ArtifactPublisher<Vec<u8>> for AtomicFilePublisher {
    type Output = PathBuf;
    type Error = RuntimeError;

    fn publish_artifact(&mut self, _plan: &ConversionPlan, artifact: Vec<u8>) -> Result<PathBuf> {
        self.publish_bytes(artifact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};
    use xdremux_engine::OutputIntent;
    use xdremux_format::isobmff::{make_box, MDAT};
    use xdremux_format::FourCC;

    #[test]
    fn runtime_error_retains_typed_sources_through_context_and_clone() {
        let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let error = RuntimeError::external("conversion", RuntimeError::external("read", io));
        let cloned = error.clone();
        assert_eq!(error, cloned);
        assert_eq!(cloned.to_string(), "conversion: read: denied");
        let context = cloned
            .source()
            .unwrap()
            .downcast_ref::<RuntimeError>()
            .unwrap();
        let source = context
            .source()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .unwrap();
        assert_eq!(source.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(source.to_string(), "denied");
        assert!(source.source().is_none());
    }

    #[test]
    fn diagnostic_only_error_has_no_invented_source() {
        let error = RuntimeError::new("input", "unsupported");
        assert!(error.source().is_none());
        assert_eq!(error.to_string(), "input: unsupported");
        assert_eq!(error, RuntimeError::new("input", "unsupported"));
        assert_ne!(error, RuntimeError::new("output", "unsupported"));
        fn assert_thread_safe<T: Send + Sync>() {}
        assert_thread_safe::<RuntimeError>();
    }

    #[test]
    fn standard_heif_body_drops_post_mdat_vendor_tail() {
        let mut source = make_box(FourCC::new(*b"ftyp"), b"heic").unwrap();
        source.extend_from_slice(&make_box(MDAT, b"base").unwrap());
        let body_len = source.len();
        source.extend_from_slice(b"vendor-tail");
        assert_eq!(
            standard_heif_body(&source, body_len).unwrap().len(),
            body_len
        );
    }

    #[test]
    fn mono_replication_preserves_logical_pixels_not_padding() {
        let raster = Raster8::new(
            2,
            2,
            4,
            RasterPixelFormat::Mono8,
            vec![1, 2, 99, 99, 3, 4, 88, 88],
        )
        .unwrap();
        let rgb = replicate_mono_to_rgb(raster).unwrap();
        assert_eq!(rgb.bytes_per_row, 6);
        assert_eq!(rgb.data, vec![1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
    }

    #[test]
    fn relative_publication_uses_current_directory_parent() {
        assert_eq!(publication_parent(Path::new("output.heic")), Path::new("."));
        assert_eq!(
            publication_parent(Path::new("artifacts/output.heic")),
            Path::new("artifacts")
        );
    }

    #[test]
    fn atomic_publisher_replaces_destination_only_on_commit() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "xdremux-runtime-{}-{unique}.heic",
            std::process::id()
        ));
        fs::write(&path, b"old").unwrap();
        let mut publisher = AtomicFilePublisher::new(path.clone());
        let plan = ConversionPlan {
            hdr_profile: HdrExportProfile::Compatible,
            output: OutputIntent::Standard,
            container: OutputContainer::Heif,
            registered_jpeg_metadata: false,
            gain_map_target: xdremux_engine::GainMapEncodeProfile {
                width: 1,
                height: 1,
                channels: GainMapChannels::Mono,
                layout: xdremux_engine::GainMapCodecLayout {
                    chroma: xdremux_format::ChromaSampling::Mono400,
                    luma_bit_depth: 8,
                    chroma_bit_depth: 8,
                },
            },
            hdr_metadata: xdremux_engine::HdrMetadataPlan::default(),
            required_capabilities: Vec::new(),
        };
        publisher.publish_artifact(&plan, b"new".to_vec()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(path).unwrap();
    }
}
