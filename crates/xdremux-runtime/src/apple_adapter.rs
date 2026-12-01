use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
use rustix::process::{kill_process_group, Pid, Signal};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use xdremux_engine::{
    apple_style_scene_scores_from_vision_observations, AppleAuxiliaryKind, AppleAuxiliaryPayload,
    AppleGainMapFacts, AppleImageAuxiliaryFacts, AppleL8Mask, AppleMetadataValue,
    AppleSemanticRole, AppleStyleSceneScores, AppleVisionClassificationObservation,
    OperationCapability,
};
use xdremux_format::FourCC;

use crate::{Result, RuntimeError};

pub(super) mod texture;

const APPLE_ADAPTER_SCHEMA_VERSION: u32 = 2;
const APPLE_ADAPTER_PERSISTENT_ARGUMENT: &str = "--persistent-json-lines";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const APPLE_COMPUTE_TIMEOUT: Duration = Duration::from_secs(300);
const PIPE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const PROCESS_REAP_BUDGET: Duration = Duration::from_millis(250);
const MAX_APPLE_ADAPTER_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_APPLE_ADAPTER_DIAGNOSTIC_BYTES: usize = 64 * 1024;
const MAX_APPLE_L8_MASK_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct AppleImageProperties {
    pub width: u32,
    pub height: u32,
    pub orientation: Option<u32>,
    pub focal_length_mm: Option<f64>,
    pub focal_length_in_35mm_film: Option<f64>,
    pub digital_zoom_ratio: Option<f64>,
    pub lens_model: Option<String>,
    pub f_number: Option<f64>,
    #[serde(default)]
    pub maker_apple_integer_dictionaries: BTreeMap<String, BTreeMap<String, i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AppleStylePropertiesFacts {
    pub framework_loaded: bool,
    pub class_available: bool,
    pub parse_succeeded: bool,
    pub style_data_length: usize,
    pub readback_written: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppleLiveStyleVideo {
    pub track_id: u32,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<AppleVideoTime>,
    pub end: AppleVideoTime,
    pub aac: Vec<AppleLiveStyleAac>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppleLiveStyleAac {
    pub track_id: u32,
    pub frames_per_packet: u32,
    pub channel_count: u32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub(super) struct AppleVideoTime {
    pub value: i64,
    pub timescale: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppleVideoToolboxMain10Facts {
    pub width: u32,
    pub height: u32,
    pub annex_b_length: usize,
    pub hvcc_length: usize,
    pub frame_lengths: Option<Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct AppleCinematicEnvelopeFacts {
    pub processed_frames: u64,
    pub focal_length_35mm: f32,
    pub aperture: f32,
    pub disparity_track_written: bool,
}

pub(super) struct AppleVideoToolboxMain10Encode<'a> {
    pub input: &'a Path,
    pub output_annex_b: &'a Path,
    pub output_hvcc: &'a Path,
    pub width: u32,
    pub height: u32,
    pub bytes_per_row: u32,
    /// Bits per RGB component in the input file. Styles sends 16-bit Apple Log codes.
    pub component_bits: u32,
    pub quality: f64,
    pub frame_count: Option<usize>,
}

#[derive(Debug)]
pub(super) struct SystemHeifHdrWrite<'a> {
    pub output: &'a Path,
    pub sdr_rgba8: &'a Path,
    pub hdr_rgba_f16: &'a Path,
    pub readback: &'a Path,
    pub width: u32,
    pub height: u32,
    pub content_headroom: f32,
    pub gain_map_as_rgb: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(super) struct SystemHeifHdrFacts {
    pub width: u32,
    pub height: u32,
    pub content_headroom_sent: Option<f32>,
    pub decoded_content_headroom: f32,
    pub decoded_width: u32,
    pub decoded_height: u32,
    pub readback_byte_count: usize,
    pub gain_map_as_rgb: Option<bool>,
    pub apple_hdr_gain_map: SystemHeifAuxiliaryPlane,
    pub iso_gain_map: SystemHeifAuxiliaryPlane,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct SystemHeifAuxiliaryPlane {
    pub present: bool,
    pub pixel_format: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppleAdapterCapabilities {
    photographic_styles: bool,
    portrait: bool,
}

impl AppleAdapterCapabilities {
    pub(super) fn operation_capabilities(&self) -> Vec<OperationCapability> {
        let mut capabilities = Vec::with_capacity(2);
        if self.photographic_styles {
            capabilities.push(OperationCapability::PhotographicStylesAdapter);
        }
        if self.portrait {
            capabilities.push(OperationCapability::PortraitAdapter);
        }
        capabilities
    }
}

pub(super) struct AppleAdapterClient {
    executable: PathBuf,
    timeout: Duration,
    session: Mutex<Option<AppleAdapterSession>>,
}

enum AdapterStreamEvent {
    Frame(Vec<u8>),
    Error(io::Error),
    Eof,
}

struct AppleAdapterSession {
    child: Option<Child>,
    stop_reading: Arc<AtomicBool>,
    stdin: Option<ChildStdin>,
    responses: mpsc::Receiver<AdapterStreamEvent>,
    stdout_reader: Option<JoinHandle<()>>,
    stderr_reader: Option<JoinHandle<Vec<u8>>>,
}

fn nonblocking(pipe: &impl AsFd) -> io::Result<()> {
    Ok(fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?)
}

fn wait_for_pipe(pipe: &impl AsFd, events: PollFlags, timeout: Duration) -> io::Result<()> {
    let timeout = Timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos().into(),
    };
    match poll(&mut [PollFd::new(pipe, events)], Some(&timeout)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

struct AdapterPipe<R> {
    pipe: R,
    stop: Arc<AtomicBool>,
    final_reads: usize,
}

impl<R: Read + AsFd> Read for AdapterPipe<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let stopping = self.stop.load(Ordering::Acquire);
            if stopping {
                if self.final_reads == 0 {
                    return Ok(0);
                }
                self.final_reads -= 1;
            }
            match self.pipe.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if stopping {
                        return Ok(0);
                    }
                    wait_for_pipe(&self.pipe, PollFlags::IN, PIPE_POLL_INTERVAL)?;
                }
                result => return result,
            }
        }
    }
}

fn write_request(stdin: &mut ChildStdin, request: &[u8], deadline: Instant) -> io::Result<()> {
    for mut chunk in [request, b"\n"] {
        while !chunk.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "request write timed out",
                ));
            }
            match stdin.write(chunk) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => chunk = &chunk[count..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    wait_for_pipe(stdin, PollFlags::OUT, remaining)?;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

fn stop_adapter_child(mut child: Child) -> Option<ExitStatus> {
    if let Some(group) = Pid::from_raw(child.id() as i32) {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = child.kill();
    let deadline = Instant::now() + PROCESS_REAP_BUDGET;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    thread::spawn(move || {
        let _ = child.wait();
    });
    None
}

impl AppleAdapterSession {
    fn spawn(executable: &Path) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg(APPLE_ADAPTER_PERSISTENT_ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|error| RuntimeError::external("Apple adapter launch", error))?;

        let (stdin, stdout, stderr) =
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
                _ => {
                    stop_adapter_child(child);
                    return Err(RuntimeError::new(
                        "Apple adapter launch",
                        "persistent helper pipes are unavailable",
                    ));
                }
            };

        if let Err(error) = nonblocking(&stdin)
            .and_then(|()| nonblocking(&stdout))
            .and_then(|()| nonblocking(&stderr))
        {
            stop_adapter_child(child);
            return Err(RuntimeError::external("Apple adapter pipe setup", error));
        }
        let stop_reading = Arc::new(AtomicBool::new(false));
        let stdout = AdapterPipe {
            pipe: stdout,
            stop: Arc::clone(&stop_reading),
            final_reads: 16,
        };
        let stderr = AdapterPipe {
            pipe: stderr,
            stop: Arc::clone(&stop_reading),
            final_reads: 16,
        };
        let (sender, responses) = mpsc::sync_channel(2);
        let stdout_reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let event = match read_bounded_adapter_frame(&mut reader) {
                    Ok(Some(frame)) => AdapterStreamEvent::Frame(frame),
                    Ok(None) => AdapterStreamEvent::Eof,
                    Err(error) => AdapterStreamEvent::Error(error),
                };
                let done = !matches!(event, AdapterStreamEvent::Frame(_));
                if sender.try_send(event).is_err() || done {
                    break;
                }
            }
        });
        let stderr_reader = thread::spawn(move || read_bounded_diagnostic(stderr));

        Ok(Self {
            child: Some(child),
            stop_reading,
            stdin: Some(stdin),
            responses,
            stdout_reader: Some(stdout_reader),
            stderr_reader: Some(stderr_reader),
        })
    }

    fn is_running(&mut self) -> Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(false);
        };
        if child
            .try_wait()
            .map_err(|error| RuntimeError::external("Apple adapter wait", error))?
            .is_none()
        {
            return Ok(true);
        }
        self.child.take();
        Ok(false)
    }

    fn invoke(&mut self, executable: &Path, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let write = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "helper stdin is unavailable"))
            .and_then(|stdin| write_request(stdin, request, deadline));
        if let Err(error) = write {
            if error.kind() == io::ErrorKind::TimedOut {
                return Err(self.timeout_error(executable, timeout));
            }
            return Err(self.execution_error(format!("request write failed: {error}")));
        }

        match self
            .responses
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(AdapterStreamEvent::Frame(frame)) if !frame.is_empty() => Ok(frame),
            Ok(AdapterStreamEvent::Frame(_)) => {
                Err(self.execution_error("adapter returned an empty response frame".to_owned()))
            }
            Ok(AdapterStreamEvent::Error(error)) => {
                Err(self.execution_error(format!("adapter stdout framing failed: {error}")))
            }
            Ok(AdapterStreamEvent::Eof) => Err(self
                .execution_error("adapter closed stdout before returning a response".to_owned())),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(self.timeout_error(executable, timeout)),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(self.execution_error("adapter response channel disconnected".to_owned()))
            }
        }
    }

    fn timeout_error(&mut self, executable: &Path, timeout: Duration) -> RuntimeError {
        self.abort();
        RuntimeError::new(
            "Apple adapter timeout",
            format!(
                "{} exceeded {} ms",
                executable.display(),
                timeout.as_millis()
            ),
        )
    }

    fn execution_error(&mut self, fallback: String) -> RuntimeError {
        let (status, stderr) = self.abort();
        let diagnostic = String::from_utf8_lossy(&stderr).trim().to_owned();
        let mut detail = fallback;
        if let Some(status) = status {
            detail.push_str(&format!("; adapter exited with {status}"));
        }
        if !diagnostic.is_empty() {
            detail.push_str(": ");
            detail.push_str(&diagnostic);
        }
        RuntimeError::new("Apple adapter execution", detail)
    }

    fn abort(&mut self) -> (Option<ExitStatus>, Vec<u8>) {
        self.stdin.take();
        let status = self.child.take().and_then(stop_adapter_child);
        self.stop_reading.store(true, Ordering::Release);
        if let Some(reader) = self.stdout_reader.take() {
            let _ = reader.join();
        }
        let stderr = self
            .stderr_reader
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default();
        (status, stderr)
    }
}

impl Drop for AppleAdapterSession {
    fn drop(&mut self) {
        self.abort();
    }
}

impl AppleAdapterClient {
    pub(super) fn new(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: executable.into(),
            timeout: DEFAULT_TIMEOUT,
            session: Mutex::new(None),
        }
    }

    pub(super) fn styles_primitive(&self, request: &Value) -> Result<Value> {
        let value: Value = self.invoke_value(request, APPLE_COMPUTE_TIMEOUT)?;
        if value["schema_version"] != APPLE_ADAPTER_SCHEMA_VERSION {
            return Err(RuntimeError::new(
                "Styles adapter",
                "unsupported response schema",
            ));
        }
        Ok(value)
    }

    pub(super) fn capabilities(&self) -> Result<AppleAdapterCapabilities> {
        let capabilities: Vec<String> = self.invoke_field(
            &json!({ "schema_version": APPLE_ADAPTER_SCHEMA_VERSION, "operation": "capabilities" }),
            "capabilities",
            self.timeout,
        )?;
        let (mut photographic_styles, mut portrait) = (false, false);
        for capability in capabilities {
            match capability.as_str() {
                "photographic-styles" => photographic_styles = true,
                "portrait" => portrait = true,
                other => {
                    return Err(RuntimeError::new(
                        "Apple adapter protocol",
                        format!("unknown capability {other:?}"),
                    ));
                }
            }
        }
        Ok(AppleAdapterCapabilities {
            photographic_styles,
            portrait,
        })
    }

    pub(super) fn supports_photographic_styles(&self) -> Result<bool> {
        Ok(self.capabilities()?.photographic_styles)
    }

    pub(super) fn generate_cinematic_envelope(
        &self,
        input: &Path,
        output: &Path,
        focal_length_35mm: f32,
        aperture: f32,
    ) -> Result<AppleCinematicEnvelopeFacts> {
        let facts: AppleCinematicEnvelopeFacts = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "cinematic-envelope",
                "input_path": input_path(input)?,
                "output_path": input_path(output)?,
                "cinematic_envelope": {
                    "focal_length_35mm": focal_length_35mm,
                    "aperture": aperture,
                },
            }),
            "cinematic_envelope",
            Duration::from_secs(3600),
        )?;
        if facts.processed_frames == 0 {
            return Err(RuntimeError::new(
                "Cinematic adapter protocol",
                "adapter completed without processing a video frame",
            ));
        }
        if facts.disparity_track_written {
            return Err(RuntimeError::new(
                "Cinematic adapter protocol",
                "pending Cinematic envelope unexpectedly materialized a disparity track",
            ));
        }
        Ok(facts)
    }

    pub(super) fn imageio_auxiliary_facts(&self, input: &Path) -> Result<AppleImageAuxiliaryFacts> {
        #[derive(Deserialize)]
        struct AuxiliaryWire {
            iso_gain_map: bool,
            disparity: bool,
            portrait_effects_matte: bool,
            skin_matte: bool,
            hair_matte: bool,
            teeth_matte: bool,
            glasses_matte: bool,
            focus_metadata: bool,
        }
        let wire: AuxiliaryWire = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-auxiliary-facts",
                "input_path": input_path(input)?,
            }),
            "auxiliary",
            self.timeout,
        )?;
        Ok(AppleImageAuxiliaryFacts {
            iso_gain_map: wire.iso_gain_map,
            disparity: wire.disparity,
            portrait_effects_matte: wire.portrait_effects_matte,
            skin_matte: wire.skin_matte,
            hair_matte: wire.hair_matte,
            teeth_matte: wire.teeth_matte,
            glasses_matte: wire.glasses_matte,
            focus_metadata: wire.focus_metadata,
        })
    }

    pub(super) fn imageio_gain_map_facts(&self, input: &Path) -> Result<AppleGainMapFacts> {
        #[derive(Deserialize)]
        struct GainMapWire {
            pixel_format: u32,
            width: u32,
            height: u32,
        }
        let wire: GainMapWire = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-gain-map-facts",
                "input_path": input_path(input)?,
            }),
            "gain_map",
            self.timeout,
        )?;
        Ok(AppleGainMapFacts {
            pixel_format: FourCC::new(wire.pixel_format.to_be_bytes()),
            width: wire.width,
            height: wire.height,
        })
    }

    pub(super) fn imageio_image_properties(&self, input: &Path) -> Result<AppleImageProperties> {
        let props: AppleImageProperties = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-image-properties",
                "input_path": input_path(input)?,
            }),
            "image_properties",
            self.timeout,
        )?;
        if props.width == 0 || props.height == 0 {
            return Err(RuntimeError::new(
                "Apple adapter protocol",
                "ImageIO image properties contain zero geometry",
            ));
        }
        Ok(props)
    }

    pub(super) fn semantic_style_properties_facts(
        &self,
        metadata: &[u8],
        expected_style_data: &[u8],
    ) -> Result<AppleStylePropertiesFacts> {
        if metadata.is_empty() || expected_style_data.is_empty() {
            return Err(RuntimeError::new(
                "Apple semantic Styles validation",
                "metadata and expected style data must be non-empty",
            ));
        }
        let sidecars = tempfile::tempdir().map_err(|error| {
            RuntimeError::external("Apple semantic Styles sidecar directory", error)
        })?;
        let metadata_path = sidecars.path().join("style-metadata.bplist");
        let readback_path = sidecars.path().join("style-data-readback.bin");
        fs::write(&metadata_path, metadata)
            .map_err(|error| RuntimeError::external("Apple semantic Styles metadata", error))?;
        let facts: AppleStylePropertiesFacts = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "semantic-style-properties-facts",
                "input_path": input_path(&metadata_path)?,
                "output_path": input_path(&readback_path)?,
            }),
            "style_properties",
            self.timeout,
        )?;
        if !facts.framework_loaded || !facts.class_available || !facts.parse_succeeded {
            return Err(RuntimeError::new(
                "Apple semantic Styles validation",
                format!("private Apple consumer did not accept Styles metadata: {facts:?}"),
            ));
        }
        if facts.style_data_length != expected_style_data.len() || !facts.readback_written {
            return Err(RuntimeError::new(
                "Apple semantic Styles validation",
                format!("private Apple consumer returned incomplete style data: {facts:?}"),
            ));
        }
        let readback = fs::read(&readback_path)
            .map_err(|error| RuntimeError::external("Apple semantic Styles readback", error))?;
        if readback != expected_style_data {
            return Err(RuntimeError::new(
                "Apple semantic Styles validation",
                "private Apple consumer changed Rust-owned key-1 style data",
            ));
        }
        Ok(facts)
    }

    pub(super) fn vision_scene_scores(&self, input: &Path) -> Result<AppleStyleSceneScores> {
        let wire: SceneClassificationWire = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "vision-scene-classification",
                "input_path": input_path(input)?,
            }),
            "scene_classification",
            APPLE_COMPUTE_TIMEOUT,
        )?;
        scene_scores_from_wire(wire)
    }

    pub(super) fn observe_live_style_video(
        &self,
        input: &Path,
        output: &Path,
    ) -> Result<AppleLiveStyleVideo> {
        self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "observe-live-style-video",
                "input_path": input_path(input)?,
                "output_path": input_path(output)?,
            }),
            "live_style_video",
            APPLE_COMPUTE_TIMEOUT,
        )
    }

    pub(super) fn videotoolbox_encode_main10(
        &self,
        encode: &AppleVideoToolboxMain10Encode<'_>,
    ) -> Result<AppleVideoToolboxMain10Facts> {
        #[derive(Deserialize)]
        struct Wire {
            width: u32,
            height: u32,
            annex_b_length: usize,
            hvcc_length: usize,
            frame_lengths: Option<Vec<usize>>,
            color_primaries: Option<String>,
            ycbcr_matrix: Option<String>,
        }
        if encode.width == 0
            || encode.height == 0
            || !encode.width.is_multiple_of(2)
            || !encode.height.is_multiple_of(2)
        {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "raster geometry must be non-zero and even",
            ));
        }
        if encode.component_bits != 16 {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "raster must be 16-bit RGB Apple Log codes",
            ));
        }
        let minimum_row = encode.width.checked_mul(6).ok_or_else(|| {
            RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "RGB16 row geometry overflows",
            )
        })?;
        if encode.bytes_per_row < minimum_row {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "RGB16 row is shorter than width * 6",
            ));
        }
        if !encode.quality.is_finite() || !(0.0..=1.0).contains(&encode.quality) {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "quality must be finite and within 0 through 1",
            ));
        }
        let mut vt = json!({
            "raw_width": encode.width,
            "raw_height": encode.height,
            "raw_bytes_per_row": encode.bytes_per_row,
            "raw_component_bits": encode.component_bits,
            "quality": encode.quality,
            "hvcc_path": input_path(encode.output_hvcc)?,
        });
        if let Some(frame_count) = encode.frame_count {
            vt["frame_count"] = json!(frame_count);
        }
        let wire: Wire = self.invoke_field(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "videotoolbox-encode-main10",
                "input_path": input_path(encode.input)?,
                "output_path": input_path(encode.output_annex_b)?,
                "video_toolbox_main10": vt,
            }),
            "video_toolbox_main10",
            APPLE_COMPUTE_TIMEOUT,
        )?;
        if encode.frame_count.is_some()
            && (wire.color_primaries.as_deref() != Some("ITU_R_2020")
                || wire.ycbcr_matrix.as_deref() != Some("ITU_R_2020"))
        {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                "the sequenced video output did not preserve Rec.2020 coding",
            ));
        }
        let facts = AppleVideoToolboxMain10Facts {
            width: wire.width,
            height: wire.height,
            annex_b_length: wire.annex_b_length,
            hvcc_length: wire.hvcc_length,
            frame_lengths: wire.frame_lengths,
        };
        if facts.width != encode.width
            || facts.height != encode.height
            || facts.annex_b_length == 0
            || facts.hvcc_length == 0
            || facts.frame_lengths.as_ref().map(Vec::len) != encode.frame_count
        {
            return Err(RuntimeError::new(
                "Apple VideoToolbox Main10 encode",
                format!("adapter returned invalid output facts: {facts:?}"),
            ));
        }
        Ok(facts)
    }

    pub(super) fn coreimage_write_heif_hdr(
        &self,
        encode: &SystemHeifHdrWrite<'_>,
    ) -> Result<SystemHeifHdrFacts> {
        validate_system_heif_geometry(encode.width, encode.height, encode.content_headroom)?;
        expect_raster_file(
            encode.sdr_rgba8,
            encode.width,
            encode.height,
            4,
            "SDR RGBA8",
        )?;
        expect_raster_file(
            encode.hdr_rgba_f16,
            encode.width,
            encode.height,
            8,
            "HDR RGBAh",
        )?;
        self.decode_system_heif_hdr(&json!({
            "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
            "operation": "coreimage-write-heif-hdr",
            "output_path": input_path(encode.output)?,
            "system_heif_hdr": {
                "sdr_path": input_path(encode.sdr_rgba8)?,
                "hdr_path": input_path(encode.hdr_rgba_f16)?,
                "readback_path": input_path(encode.readback)?,
                "width": encode.width,
                "height": encode.height,
                "content_headroom": encode.content_headroom,
                "gain_map_as_rgb": encode.gain_map_as_rgb,
            },
        }))
    }

    pub(super) fn imageio_read_system_hdr(
        &self,
        input: &Path,
        readback: &Path,
    ) -> Result<SystemHeifHdrFacts> {
        self.decode_system_heif_hdr(&json!({
            "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
            "operation": "imageio-read-system-hdr",
            "input_path": input_path(input)?,
            "system_heif_hdr": { "readback_path": input_path(readback)? },
        }))
    }

    fn decode_system_heif_hdr(&self, request: &Value) -> Result<SystemHeifHdrFacts> {
        let facts: SystemHeifHdrFacts =
            self.invoke_field(request, "system_heif_hdr", APPLE_COMPUTE_TIMEOUT)?;
        if facts.decoded_width == 0 || facts.decoded_height == 0 || facts.readback_byte_count == 0 {
            return Err(RuntimeError::new(
                "system HEIF HDR readback",
                format!("adapter returned empty HDR geometry: {facts:?}"),
            ));
        }
        Ok(facts)
    }

    pub(super) fn imageio_write_auxiliary(
        &self,
        input: &Path,
        output: &Path,
        payloads: &[AppleAuxiliaryPayload],
    ) -> Result<()> {
        self.imageio_write_auxiliary_with_properties(input, output, payloads, BTreeMap::new())
    }

    pub(super) fn imageio_write_auxiliary_with_properties(
        &self,
        input: &Path,
        output: &Path,
        payloads: &[AppleAuxiliaryPayload],
        maker_apple_integer_dictionaries: BTreeMap<String, BTreeMap<String, i64>>,
    ) -> Result<()> {
        if payloads.is_empty() {
            return Err(RuntimeError::new(
                "Apple ImageIO auxiliary write",
                "auxiliary payload set is empty",
            ));
        }
        let sidecars = tempfile::tempdir().map_err(|error| {
            RuntimeError::external("Apple ImageIO auxiliary sidecar directory", error)
        })?;
        let mut wire_payloads = Vec::with_capacity(payloads.len());
        for (index, payload) in payloads.iter().enumerate() {
            let sidecar = sidecars.path().join(format!("auxiliary-{index}.bin"));
            fs::write(&sidecar, &payload.data).map_err(|error| {
                RuntimeError::external("Apple ImageIO auxiliary sidecar write", error)
            })?;
            wire_payloads.push(auxiliary_payload_wire(payload, &sidecar)?);
        }
        let mut request = json!({
            "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
            "operation": "imageio-write-auxiliary",
            "input_path": input_path(input)?,
            "output_path": input_path(output)?,
            "auxiliary_payloads": wire_payloads,
        });
        if !maker_apple_integer_dictionaries.is_empty() {
            request["maker_apple_integer_dictionaries"] = json!(maker_apple_integer_dictionaries);
        }
        self.invoke_ack(&request, self.timeout)
    }

    pub(super) fn imageio_encode_source_image(
        &self,
        source_image: &Path,
        output: &Path,
        lossy_quality: f64,
    ) -> Result<()> {
        if !lossy_quality.is_finite() || !(0.0..=1.0).contains(&lossy_quality) {
            return Err(RuntimeError::new(
                "Apple ImageIO source-image encode",
                "lossy quality must be finite and within 0 through 1",
            ));
        }
        self.invoke_ack(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-encode-source-image",
                "input_path": input_path(source_image)?,
                "output_path": input_path(output)?,
                "lossy_quality": lossy_quality,
            }),
            self.timeout,
        )
    }

    pub(super) fn imageio_merge_metadata(
        &self,
        input: &Path,
        metadata_source: &Path,
        output: &Path,
    ) -> Result<()> {
        self.invoke_ack(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-merge-metadata",
                "input_path": input_path(input)?,
                "output_path": input_path(output)?,
                "metadata_source_path": input_path(metadata_source)?,
            }),
            self.timeout,
        )
    }

    pub(super) fn imageio_merge_xmp_metadata(
        &self,
        input: &Path,
        xmp: &[u8],
        output: &Path,
    ) -> Result<()> {
        let sidecar = tempfile::tempdir()
            .map_err(|error| RuntimeError::external("Apple ImageIO XMP sidecar", error))?;
        let xmp_path = sidecar.path().join("primary-metadata.xmp");
        fs::write(&xmp_path, xmp)
            .map_err(|error| RuntimeError::external("Apple ImageIO XMP sidecar write", error))?;
        self.invoke_ack(
            &json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "imageio-merge-xmp",
                "input_path": input_path(input)?,
                "output_path": input_path(output)?,
                "primary_metadata_xmp_path": input_path(&xmp_path)?,
            }),
            self.timeout,
        )
    }

    pub(super) fn coreimage_render_l8(
        &self,
        mask: &AppleL8Mask,
        target_width: u32,
        target_height: u32,
        orientation: u8,
    ) -> Result<AppleL8Mask> {
        if !(1..=8).contains(&orientation) {
            return Err(RuntimeError::new(
                "Apple CoreImage L8 render",
                format!("orientation {orientation} is outside 1 through 8"),
            ));
        }
        self.run_coreimage_l8(mask, target_width, target_height, |in_path, out_path| {
            Ok(json!({
                "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                "operation": "coreimage-render-l8",
                "output_path": input_path(out_path)?,
                "render_l8": {
                    "mask_path": input_path(in_path)?,
                    "source_width": mask.width,
                    "source_height": mask.height,
                    "target_width": target_width,
                    "target_height": target_height,
                    "orientation": orientation,
                },
            }))
        })
    }

    pub(super) fn coreimage_edge_preserve_upsample_l8(
        &self,
        guide: &Path,
        small_mask: &AppleL8Mask,
        target_width: u32,
        target_height: u32,
        spatial_sigma: f32,
        luma_sigma: f32,
    ) -> Result<AppleL8Mask> {
        if !spatial_sigma.is_finite()
            || spatial_sigma <= 0.0
            || !luma_sigma.is_finite()
            || luma_sigma <= 0.0
        {
            return Err(RuntimeError::new(
                "Apple CoreImage L8 upsample",
                "spatial and luma sigma must be finite and positive",
            ));
        }
        self.run_coreimage_l8(
            small_mask,
            target_width,
            target_height,
            |in_path, out_path| {
                Ok(json!({
                    "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
                    "operation": "coreimage-edge-preserve-upsample-l8",
                    "input_path": input_path(guide)?,
                    "output_path": input_path(out_path)?,
                    "edge_preserve_upsample": {
                        "small_mask_path": input_path(in_path)?,
                        "small_width": small_mask.width,
                        "small_height": small_mask.height,
                        "target_width": target_width,
                        "target_height": target_height,
                        "spatial_sigma": spatial_sigma,
                        "luma_sigma": luma_sigma,
                    },
                }))
            },
        )
    }

    fn run_coreimage_l8(
        &self,
        mask: &AppleL8Mask,
        target_width: u32,
        target_height: u32,
        build_request: impl FnOnce(&Path, &Path) -> Result<Value>,
    ) -> Result<AppleL8Mask> {
        let source_bytes =
            checked_l8_byte_count(mask.width, mask.height, "Apple CoreImage L8 input")?;
        if mask.pixels.len() != source_bytes {
            return Err(RuntimeError::new(
                "Apple CoreImage L8 input",
                format!(
                    "mask has {} bytes; expected {source_bytes}",
                    mask.pixels.len()
                ),
            ));
        }
        let target_bytes =
            checked_l8_byte_count(target_width, target_height, "Apple CoreImage L8 output")?;
        let sidecars = tempfile::tempdir()
            .map_err(|error| RuntimeError::external("Apple CoreImage L8 sidecars", error))?;
        let in_path = sidecars.path().join("input.l8");
        let out_path = sidecars.path().join("output.l8");
        fs::write(&in_path, &mask.pixels)
            .map_err(|error| RuntimeError::external("Apple CoreImage L8 input write", error))?;
        let request = build_request(&in_path, &out_path)?;
        self.invoke_ack(&request, APPLE_COMPUTE_TIMEOUT)?;
        let metadata = fs::metadata(&out_path)
            .map_err(|error| RuntimeError::external("Apple CoreImage L8 output metadata", error))?;
        if metadata.len() != u64::try_from(target_bytes).unwrap_or(u64::MAX) {
            return Err(RuntimeError::new(
                "Apple CoreImage L8 output",
                format!(
                    "sidecar has {} bytes; expected {target_bytes}",
                    metadata.len()
                ),
            ));
        }
        let pixels = fs::read(&out_path)
            .map_err(|error| RuntimeError::external("Apple CoreImage L8 output read", error))?;
        AppleL8Mask::new(target_width, target_height, pixels)
            .map_err(|error| RuntimeError::external("Apple CoreImage L8 output", error))
    }

    pub(super) fn vision_semantic_mattes(
        &self,
        input: &Path,
        roles: &[AppleSemanticRole],
        orientation: Option<u32>,
    ) -> Result<BTreeMap<AppleSemanticRole, AppleL8Mask>> {
        #[derive(Deserialize)]
        struct SemanticMaskWire {
            role: String,
            width: u32,
            height: u32,
            pixel_format: u32,
        }
        if roles.is_empty() {
            return Err(RuntimeError::new(
                "Apple Vision semantic mattes",
                "requested role set is empty",
            ));
        }
        let expected = roles.iter().copied().collect::<BTreeSet<_>>();
        if expected.len() != roles.len() {
            return Err(RuntimeError::new(
                "Apple Vision semantic mattes",
                "requested role set contains duplicates",
            ));
        }

        let output_directory = tempfile::tempdir()
            .map_err(|error| RuntimeError::external("Apple Vision temporary directory", error))?;
        let mut request = json!({
            "schema_version": APPLE_ADAPTER_SCHEMA_VERSION,
            "operation": "vision-semantic-mattes",
            "input_path": input_path(input)?,
            "output_path": input_path(output_directory.path())?,
            "roles": roles.iter().map(|role| semantic_role_wire(*role)).collect::<Vec<_>>(),
        });
        if let Some(orientation) = orientation {
            request["orientation"] = json!(orientation);
        }
        let semantic_masks: Vec<SemanticMaskWire> =
            self.invoke_field(&request, "semantic_masks", APPLE_COMPUTE_TIMEOUT)?;

        let mut masks = BTreeMap::new();
        for wire in semantic_masks {
            let role = parse_semantic_role(&wire.role)?;
            if !expected.contains(&role) {
                return Err(RuntimeError::new(
                    "Apple Vision semantic mattes",
                    format!("adapter returned unrequested role {:?}", role),
                ));
            }
            if FourCC::new(wire.pixel_format.to_be_bytes()) != FourCC::new(*b"L008") {
                return Err(RuntimeError::new(
                    "Apple Vision semantic mattes",
                    format!("role {:?} is not L008", role),
                ));
            }
            let expected_bytes =
                checked_l8_byte_count(wire.width, wire.height, "Apple Vision semantic mattes")?;
            let path = output_directory
                .path()
                .join(format!("{}.l8", semantic_role_wire(role)));
            let metadata = fs::metadata(&path).map_err(|error| {
                RuntimeError::external("Apple Vision semantic mask metadata", error)
            })?;
            if metadata.len() != u64::try_from(expected_bytes).unwrap_or(u64::MAX) {
                return Err(RuntimeError::new(
                    "Apple Vision semantic mattes",
                    format!(
                        "role {:?} has {} bytes; expected {}",
                        role,
                        metadata.len(),
                        expected_bytes
                    ),
                ));
            }
            let pixels = fs::read(&path).map_err(|error| {
                RuntimeError::external("Apple Vision semantic mask read", error)
            })?;
            let mask = AppleL8Mask::new(wire.width, wire.height, pixels)
                .map_err(|error| RuntimeError::external("Apple Vision semantic mask", error))?;
            if masks.insert(role, mask).is_some() {
                return Err(RuntimeError::new(
                    "Apple Vision semantic mattes",
                    format!("adapter returned duplicate role {:?}", role),
                ));
            }
        }

        let observed = masks.keys().copied().collect::<BTreeSet<_>>();
        if observed != expected {
            let missing = expected.difference(&observed).copied().collect::<Vec<_>>();
            return Err(RuntimeError::new(
                "Apple Vision semantic mattes",
                format!("adapter omitted required roles: {missing:?}"),
            ));
        }
        Ok(masks)
    }

    fn invoke_value<T: DeserializeOwned>(
        &self,
        request: &impl Serialize,
        timeout: Duration,
    ) -> Result<T> {
        let bytes = serde_json::to_vec(request)
            .map_err(|error| RuntimeError::external("Apple adapter request encoding", error))?;
        let output = self.invoke(&bytes, timeout)?;
        serde_json::from_slice(&output)
            .map_err(|error| RuntimeError::external("Apple adapter response decoding", error))
    }

    fn invoke_field<T: DeserializeOwned>(
        &self,
        request: &impl Serialize,
        field: &str,
        timeout: Duration,
    ) -> Result<T> {
        let mut envelope: Value = self.invoke_value(request, timeout)?;
        let schema = envelope["schema_version"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                RuntimeError::new(
                    "Apple adapter protocol",
                    "missing schema_version in response",
                )
            })?;
        validate_schema(schema)?;
        let value = envelope
            .as_object_mut()
            .and_then(|map| map.remove(field))
            .ok_or_else(|| {
                RuntimeError::new(
                    "Apple adapter response decoding",
                    format!("missing field {field:?}"),
                )
            })?;
        serde_json::from_value(value)
            .map_err(|error| RuntimeError::external("Apple adapter response decoding", error))
    }

    fn invoke_ack(&self, request: &impl Serialize, timeout: Duration) -> Result<()> {
        let response: AckResponse = self.invoke_value(request, timeout)?;
        validate_schema(response.schema_version)
    }

    fn invoke(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        if request.is_empty() {
            return Err(RuntimeError::new(
                "Apple adapter protocol",
                "request frame is empty",
            ));
        }
        if request.len() > MAX_APPLE_ADAPTER_FRAME_BYTES {
            return Err(RuntimeError::new(
                "Apple adapter protocol",
                format!(
                    "request frame has {} bytes; maximum is {}",
                    request.len(),
                    MAX_APPLE_ADAPTER_FRAME_BYTES
                ),
            ));
        }
        if request.iter().any(|byte| matches!(*byte, b'\n' | b'\r')) {
            return Err(RuntimeError::new(
                "Apple adapter protocol",
                "request frame contains a raw line delimiter",
            ));
        }

        let mut session = self.session.lock().map_err(|_| {
            RuntimeError::new(
                "Apple adapter session",
                "persistent session mutex is poisoned",
            )
        })?;
        let needs_restart = if let Some(current) = session.as_mut() {
            match current.is_running() {
                Ok(running) => !running,
                Err(error) => {
                    session.take();
                    return Err(error);
                }
            }
        } else {
            true
        };
        if needs_restart {
            session.take();
            *session = Some(AppleAdapterSession::spawn(&self.executable)?);
        }

        let result = session
            .as_mut()
            .expect("persistent session was initialized")
            .invoke(&self.executable, request, timeout);
        if result.is_err() {
            session.take();
        }
        result
    }
}

fn checked_l8_byte_count(width: u32, height: u32, context: &'static str) -> Result<usize> {
    if width == 0 || height == 0 {
        return Err(RuntimeError::new(context, "mask geometry must be non-zero"));
    }
    let bytes = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or_else(|| RuntimeError::new(context, "mask geometry overflows"))?;
    if bytes > MAX_APPLE_L8_MASK_BYTES {
        return Err(RuntimeError::new(
            context,
            "mask exceeds 128 MiB safety limit",
        ));
    }
    Ok(bytes)
}

fn input_path(input: &Path) -> Result<String> {
    input.to_str().map(ToOwned::to_owned).ok_or_else(|| {
        RuntimeError::new(
            "Apple adapter protocol",
            "path is not valid UTF-8 for the JSON transport",
        )
    })
}

fn semantic_role_wire(role: AppleSemanticRole) -> &'static str {
    match role {
        AppleSemanticRole::Person => "person",
        AppleSemanticRole::Skin => "skin",
        AppleSemanticRole::Hair => "hair",
        AppleSemanticRole::Teeth => "teeth",
        AppleSemanticRole::Glasses => "glasses",
        AppleSemanticRole::Sky => "sky",
    }
}

fn parse_semantic_role(role: &str) -> Result<AppleSemanticRole> {
    match role {
        "person" => Ok(AppleSemanticRole::Person),
        "skin" => Ok(AppleSemanticRole::Skin),
        "hair" => Ok(AppleSemanticRole::Hair),
        "teeth" => Ok(AppleSemanticRole::Teeth),
        "glasses" => Ok(AppleSemanticRole::Glasses),
        "sky" => Ok(AppleSemanticRole::Sky),
        other => Err(RuntimeError::new(
            "Apple adapter protocol",
            format!("unknown semantic role {other:?}"),
        )),
    }
}

fn auxiliary_kind_wire(kind: AppleAuxiliaryKind) -> Result<&'static str> {
    match kind {
        AppleAuxiliaryKind::Disparity => Ok("disparity"),
        AppleAuxiliaryKind::PortraitEffectsMatte => Ok("portrait-effects-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Skin) => Ok("skin-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Hair) => Ok("hair-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Teeth) => Ok("teeth-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Glasses) => Ok("glasses-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Sky) => Ok("sky-matte"),
        AppleAuxiliaryKind::SemanticSegmentation(AppleSemanticRole::Person) => {
            Err(RuntimeError::new(
                "Apple adapter protocol",
                "person mask has no ImageIO semantic matte auxiliary type",
            ))
        }
    }
}

fn auxiliary_payload_wire(payload: &AppleAuxiliaryPayload, data_path: &Path) -> Result<Value> {
    let metadata = payload
        .metadata
        .iter()
        .map(|tag| match &tag.value {
            AppleMetadataValue::Text(value) => json!({ "path": tag.path, "text": value }),
            AppleMetadataValue::Numbers(values) => json!({ "path": tag.path, "numbers": values }),
        })
        .collect::<Vec<_>>();
    let namespaces = payload
        .namespaces
        .iter()
        .map(|ns| json!({ "uri": ns.uri, "prefix": ns.prefix }))
        .collect::<Vec<_>>();
    let mut obj = json!({
        "kind": auxiliary_kind_wire(payload.kind)?,
        "data_path": input_path(data_path)?,
        "width": payload.description.width,
        "height": payload.description.height,
        "bytes_per_row": payload.description.bytes_per_row,
        "pixel_format": u32::from_be_bytes(*payload.description.pixel_format.as_bytes()),
        "namespaces": namespaces,
        "metadata": metadata,
    });
    if let Some(orientation) = payload.description.orientation {
        obj["orientation"] = json!(u32::from(orientation));
    }
    Ok(obj)
}

fn validate_system_heif_geometry(width: u32, height: u32, content_headroom: f32) -> Result<()> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(RuntimeError::new(
            "system HEIF HDR encode",
            "raster geometry must be non-zero and even",
        ));
    }
    let unknown = content_headroom.abs() <= f32::EPSILON;
    if !content_headroom.is_finite() || (!unknown && content_headroom < 1.0) {
        return Err(RuntimeError::new(
            "system HEIF HDR encode",
            "content headroom must be 0 or at least 1",
        ));
    }
    Ok(())
}

fn expect_raster_file(
    path: &Path,
    width: u32,
    height: u32,
    bytes_per_pixel: u64,
    label: &str,
) -> Result<()> {
    let length = fs::metadata(path)
        .map_err(|error| RuntimeError::external("system HEIF HDR encode", error))?
        .len();
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or_else(|| {
            RuntimeError::new("system HEIF HDR encode", "raster byte count overflows")
        })?;
    if length != expected {
        return Err(RuntimeError::new(
            "system HEIF HDR encode",
            format!("{label} has {length} bytes; expected {expected}"),
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct AckResponse {
    schema_version: u32,
}

#[derive(Debug, Deserialize)]
struct SceneClassificationWire {
    observations: Vec<SceneObservationWire>,
    request_class: String,
    revision: u32,
}

#[derive(Debug, Deserialize)]
struct SceneObservationWire {
    identifier: String,
    confidence: f64,
}

fn scene_scores_from_wire(wire: SceneClassificationWire) -> Result<AppleStyleSceneScores> {
    if wire.request_class != "VNClassifyImageRequest" {
        return Err(RuntimeError::new(
            "Apple adapter protocol",
            format!("unexpected Vision request class {:?}", wire.request_class),
        ));
    }
    if wire.revision == 0 {
        return Err(RuntimeError::new(
            "Apple adapter protocol",
            "Vision request revision must be non-zero",
        ));
    }
    let mut observations = Vec::with_capacity(wire.observations.len());
    for observation in wire.observations {
        if observation.identifier.is_empty() {
            return Err(RuntimeError::new(
                "Apple adapter protocol",
                "Vision classification returned an empty identifier",
            ));
        }
        if !observation.confidence.is_finite() || !(0.0..=1.0).contains(&observation.confidence) {
            return Err(RuntimeError::new(
                "Apple Vision scene classification",
                format!(
                    "confidence for {:?} is outside 0 through 1: {}",
                    observation.identifier, observation.confidence
                ),
            ));
        }
        observations.push(AppleVisionClassificationObservation::new(
            observation.identifier,
            observation.confidence,
        ));
    }
    apple_style_scene_scores_from_vision_observations(&observations)
        .map_err(|error| RuntimeError::new("Apple Vision scene policy", error.to_string()))
}

fn validate_schema(schema_version: u32) -> Result<()> {
    if schema_version != APPLE_ADAPTER_SCHEMA_VERSION {
        return Err(RuntimeError::new(
            "Apple adapter protocol",
            format!(
                "unsupported schema_version {schema_version}; expected {APPLE_ADAPTER_SCHEMA_VERSION}"
            ),
        ));
    }
    Ok(())
}

fn read_bounded_adapter_frame(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Apple adapter response ended without a newline",
            ));
        }

        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            if frame.len().saturating_add(newline) > MAX_APPLE_ADAPTER_FRAME_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Apple adapter response frame exceeds safety limit",
                ));
            }
            frame.extend_from_slice(&available[..newline]);
            reader.consume(newline + 1);
            if frame.last() == Some(&b'\r') {
                frame.pop();
            }
            return Ok(Some(frame));
        }

        let chunk_len = available.len();
        if frame.len().saturating_add(chunk_len) > MAX_APPLE_ADAPTER_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Apple adapter response frame exceeds safety limit",
            ));
        }
        frame.extend_from_slice(available);
        reader.consume(chunk_len);
    }
}

fn read_bounded_diagnostic(mut reader: impl Read) -> Vec<u8> {
    let mut diagnostic = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let remaining = MAX_APPLE_ADAPTER_DIAGNOSTIC_BYTES.saturating_sub(diagnostic.len());
                let retained = count.min(remaining);
                diagnostic.extend_from_slice(&buffer[..retained]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    diagnostic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_properties_wire_is_platform_facts_only() {
        #[derive(Deserialize)]
        struct Envelope {
            schema_version: u32,
            image_properties: AppleImageProperties,
        }
        let response: Envelope = serde_json::from_slice(
            br#"{"schema_version":2,"image_properties":{"width":4032,"height":3024,"orientation":6,"focal_length_mm":8.67,"focal_length_in_35mm_film":48,"digital_zoom_ratio":2,"lens_model":"OPPO camera 24mm","f_number":1.8}}"#,
        )
        .unwrap();
        assert_eq!(response.schema_version, 2);
        let properties = response.image_properties;
        assert_eq!(properties.width, 4032);
        assert_eq!(properties.height, 3024);
        assert_eq!(properties.orientation, Some(6));
        assert_eq!(properties.focal_length_in_35mm_film, Some(48.0));
        assert_eq!(properties.lens_model.as_deref(), Some("OPPO camera 24mm"));
    }

    #[test]
    fn scene_classification_wire_is_raw_and_rust_owns_bucketing() {
        #[derive(Deserialize)]
        struct Envelope {
            scene_classification: SceneClassificationWire,
        }
        let response: Envelope = serde_json::from_slice(
            br#"{"schema_version":2,"scene_classification":{"observations":[{"identifier":"meal","confidence":0.31},{"identifier":"dish","confidence":0.74},{"identifier":"sunrise","confidence":0.42},{"identifier":"room","confidence":0.55},{"identifier":"outdoor","confidence":0.63},{"identifier":"cat","confidence":0.99}],"request_class":"VNClassifyImageRequest","revision":3}}"#,
        )
        .unwrap();
        let scores = scene_scores_from_wire(response.scene_classification).unwrap();
        assert_eq!(scores.food, 0.74);
        assert_eq!(scores.sunset, 0.42);
        assert_eq!(scores.indoor, 0.55);
        assert_eq!(scores.outdoor, 0.63);
    }

    #[test]
    fn scene_classification_wire_rejects_invalid_platform_confidence() {
        let wire = SceneClassificationWire {
            observations: vec![SceneObservationWire {
                identifier: "food".to_owned(),
                confidence: 1.5,
            }],
            request_class: "VNClassifyImageRequest".to_owned(),
            revision: 3,
        };
        let error = scene_scores_from_wire(wire).unwrap_err();
        assert!(error.to_string().contains("outside 0 through 1"));
    }

    #[test]
    fn persistent_session_reuses_process_and_recovers_after_crash() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().expect("create fake Apple adapter directory");
        let helper = temporary.path().join("fake-apple-adapter.sh");
        std::fs::write(
            &helper,
            r#"#!/bin/sh
set -eu
[ "${1:-}" = "--persistent-json-lines" ] || exit 9
printf 'launch\n' >> "$0.log"
count=0
while IFS= read -r request; do
    count=$((count + 1))
    if [ "$count" -eq 2 ]; then
        printf 'synthetic crash\n' >&2
        exit 7
    fi
    printf '%s\n' '{"schema_version":2,"capabilities":[]}'
done
"#,
        )
        .expect("write fake Apple adapter");
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let client = AppleAdapterClient::new(&helper);
        client.capabilities().expect("first request must succeed");
        let error = client
            .capabilities()
            .expect_err("second request must observe helper crash");
        assert!(error.to_string().contains("synthetic crash"), "{error}");
        client
            .capabilities()
            .expect("client must restart helper after crash");

        let launch_log = PathBuf::from(format!("{}.log", helper.display()));
        let launches = std::fs::read_to_string(launch_log).unwrap();
        assert_eq!(launches.lines().count(), 2);
    }

    #[test]
    fn request_write_shares_the_response_deadline() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("not-reading.sh");
        fs::write(&executable, "#!/bin/sh\nsleep 2\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let client = AppleAdapterClient::new(&executable);
        let started = Instant::now();
        let failure = client
            .invoke(&vec![b'x'; 1024 * 1024], Duration::from_millis(70))
            .unwrap_err();
        assert!(
            failure.to_string().contains("Apple adapter timeout"),
            "{failure}"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn protocol_failure_reaps_children_holding_helper_pipes() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("inherited-pipes.sh");
        fs::write(
            &executable,
            "#!/bin/sh\nread request\nprintf 'ready\\n'\nread request\nsleep 15 &\nprintf '\\n'\nwait\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();

        let client = AppleAdapterClient::new(&executable);
        assert_eq!(client.invoke(b"{}", DEFAULT_TIMEOUT).unwrap(), b"ready");
        let started = Instant::now();
        let failure = client.invoke(b"{}", DEFAULT_TIMEOUT).unwrap_err();
        assert!(failure.to_string().contains("empty response"), "{failure}");
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "helper cleanup waited for the descendant to close inherited pipes"
        );
    }

    #[test]
    fn persistent_response_reader_rejects_oversized_frame() {
        let mut payload = vec![b'x'; MAX_APPLE_ADAPTER_FRAME_BYTES + 1];
        payload.push(b'\n');
        let mut reader = BufReader::new(std::io::Cursor::new(payload));
        let error = read_bounded_adapter_frame(&mut reader).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
