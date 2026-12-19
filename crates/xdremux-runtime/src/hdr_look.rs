//! Discovery and exclusive publication for still and Live Photo HDR look.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xdremux_format::Sha256;
use xdremux_format::Uuid;

use xdremux_engine::{plan_hdr_look_mode, HdrLookMode, LivePhotoOutput};
use xdremux_motion_photo::apple;

use crate::{Result, RuntimeError};

#[cfg(target_os = "macos")]
mod live;
#[cfg(target_os = "macos")]
mod route_a;

const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize)]
pub struct HdrLookItem {
    pub input: PathBuf,
    pub output: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_video: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_video: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HdrLookPlan {
    pub schema_version: u32,
    pub output_dir: PathBuf,
    pub de_ltm: bool,
    pub hdr_upconvert: bool,
    pub live_photo_output: LivePhotoOutput,
    pub max_edge: u32,
    pub items: Vec<HdrLookItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrLookStatus {
    Success,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct HdrLookResult {
    #[serde(flatten)]
    pub item: HdrLookItem,
    pub status: HdrLookStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<HdrLookVideoReceipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HdrLookVideoReceipt {
    pub width: u16,
    pub height: u16,
    pub frames: usize,
    pub thumbnail_keyframes: usize,
    pub still_anchor_frame: usize,
    pub still_board_inserted: bool,
    pub still_gap_seconds: Option<f64>,
    pub minimum_motion_correlation: f64,
    pub still_registration_correlation: Option<f64>,
    pub native_reversal: bool,
    pub style_bypassed: bool,
    pub source_bps: u64,
    pub target_bps: u64,
    pub encoded_bps: u64,
}

#[derive(Debug, Serialize)]
pub struct HdrLookReceipt {
    pub schema_version: u32,
    pub command: &'static str,
    pub output_dir: PathBuf,
    pub de_ltm: bool,
    pub hdr_upconvert: bool,
    pub live_photo_output: LivePhotoOutput,
    pub max_edge: u32,
    pub results: Vec<HdrLookResult>,
    pub failures: usize,
}

fn failure(message: impl Into<String>) -> RuntimeError {
    RuntimeError::new("HDR look", message)
}
fn io(error: std::io::Error) -> RuntimeError {
    RuntimeError::external("HDR look filesystem", error)
}
fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("heic") || s.eq_ignore_ascii_case("heif"))
}
fn movie(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mov"))
}
fn generated(path: &Path) -> bool {
    path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        s.starts_with('.')
            || lower.ends_with(".reconstructed")
            || lower.ends_with(".hdr-look")
            || lower.ends_with(".hdr-look.heic")
            || lower.ends_with(".hdr-look.mov")
    })
}
fn pvt(path: &Path) -> bool {
    path.extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("pvt"))
}

fn validate_destination(path: &Path) -> Result<()> {
    if path.ancestors().skip(1).any(pvt) {
        return Err(failure("refusing to write inside a .pvt package"));
    }
    crate::live_photo_package::validate_output_parent(path)
}

fn discover(
    directory: &Path,
    recursive: bool,
    output: &Path,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(directory).map_err(io)? {
        let entry = entry.map_err(io)?;
        let kind = entry.file_type().map_err(io)?;
        let path = entry.path();
        if kind.is_symlink()
            || generated(&path)
            || (kind.is_dir() && pvt(&path))
            || (path == output && path != directory)
        {
            continue;
        }
        if kind.is_file() && (supported(&path) || movie(&path)) {
            inputs.insert(fs::canonicalize(path).map_err(io)?);
        } else if kind.is_dir() && recursive {
            discover(&path, true, output, inputs)?;
        }
    }
    Ok(())
}

pub fn plan_hdr_look(
    paths: &[PathBuf],
    output: Option<&Path>,
    recursive: bool,
    de_ltm: bool,
    hdr_upconvert: bool,
    max_edge: u32,
) -> Result<HdrLookPlan> {
    plan_hdr_look_with_live_output(
        paths,
        output,
        recursive,
        de_ltm,
        hdr_upconvert,
        max_edge,
        LivePhotoOutput::Pair,
    )
}

fn same_stem(a: &Path, b: &Path) -> bool {
    a.parent() == b.parent()
        && a.file_stem()
            .zip(b.file_stem())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

fn discover_siblings(path: &Path, inputs: &mut BTreeSet<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(
        path.parent()
            .ok_or_else(|| failure("input has no parent directory"))?,
    )
    .map_err(io)?
    {
        let entry = entry.map_err(io)?;
        let sibling = entry.path();
        if entry.file_type().map_err(io)?.is_file()
            && same_stem(path, &sibling)
            && !generated(&sibling)
            && (if movie(path) {
                supported(&sibling)
            } else {
                movie(&sibling)
            })
        {
            inputs.insert(fs::canonicalize(sibling).map_err(io)?);
        }
    }
    Ok(())
}

/// Read-only discovery. Explicit MOVs can be joined by identifier when renamed.
pub fn plan_hdr_look_with_live_output(
    paths: &[PathBuf],
    output: Option<&Path>,
    recursive: bool,
    de_ltm: bool,
    hdr_upconvert: bool,
    max_edge: u32,
    live_photo_output: LivePhotoOutput,
) -> Result<HdrLookPlan> {
    plan_hdr_look_mode(de_ltm, hdr_upconvert).map_err(failure)?;
    xdremux_engine::plan_style_reconstruction(max_edge).map_err(failure)?;
    if paths.is_empty() {
        return Err(failure("provide a photo or directory"));
    }
    let roots = paths
        .iter()
        .map(|p| fs::canonicalize(p).map_err(io))
        .collect::<Result<Vec<_>>>()?;
    if let Some(path) = output {
        validate_destination(&path.join("planned-output"))?;
    }
    let output_dir = match output {
        Some(path) if path.exists() => {
            if !path.is_dir() {
                return Err(failure("output directory is an existing file"));
            }
            fs::canonicalize(path).map_err(io)?
        }
        Some(path) if path.is_absolute() => path.to_owned(),
        Some(path) => std::env::current_dir().map_err(io)?.join(path),
        None => roots[0]
            .parent()
            .ok_or_else(|| failure("choose an output directory for a filesystem root"))?
            .join(format!(
                "HDR-Look-{}",
                &Uuid::new_v4().simple().to_string()[..8]
            )),
    };
    validate_destination(&output_dir.join("planned-output"))?;
    let mut inputs = BTreeSet::new();
    if output_dir.to_str().is_none() {
        return Err(failure("output path is not UTF-8"));
    }
    let mut requested_movies = BTreeSet::new();
    for root in roots {
        if root.is_file() && (supported(&root) || movie(&root)) {
            if movie(&root) {
                requested_movies.insert(root.clone());
            }
            discover_siblings(&root, &mut inputs)?;
            inputs.insert(root);
        } else if root.is_dir() && !pvt(&root) {
            discover(&root, recursive, &output_dir, &mut inputs)?;
        } else {
            return Err(failure(format!(
                "expected a HEIC/HEIF photo, Live Photo MOV or directory: {}",
                root.display()
            )));
        }
    }
    if !inputs.iter().any(|path| supported(path)) {
        return Err(failure("no HEIC/HEIF photos found"));
    }
    let mut destinations = BTreeMap::new();
    let mut items = Vec::new();
    let mut assigned_movies = BTreeSet::new();
    let (movies, stills): (Vec<_>, Vec<_>) = inputs.into_iter().partition(|path| movie(path));
    for input in stills {
        let name = input
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(|| failure("input file name is not UTF-8"))?;
        let path = input
            .to_str()
            .ok_or_else(|| failure("input path is not UTF-8"))?;
        let hash = Sha256::digest(path.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut candidates = movies
            .iter()
            .filter(|video| same_stem(&input, video))
            .collect::<Vec<_>>();
        if candidates.is_empty() && !requested_movies.is_empty() {
            let identifier = apple::read_still_identifier(&fs::read(&input).map_err(io)?)
                .map_err(|e| RuntimeError::external("Live Photo still identifier", e))?;
            if let Some(identifier) = identifier {
                for video in &requested_movies {
                    let paired = apple::read_movie_identifier(&fs::read(video).map_err(io)?)
                        .map_err(|e| RuntimeError::external("Live Photo MOV identifier", e))?;
                    if paired.as_deref() == Some(&identifier) {
                        candidates.push(video);
                    }
                }
            }
        }
        if candidates.len() > 1 {
            return Err(failure(format!(
                "ambiguous companion MOV for {}",
                input.display()
            )));
        }
        let input_video = candidates.first().map(|path| (*path).clone());
        if let Some(video) = &input_video {
            if !assigned_movies.insert(video.clone()) {
                return Err(failure(format!("ambiguous still for {}", video.display())));
            }
        }
        let basename = format!("{name}.{}.hdr-look", &hash[..12]);
        let package = input_video.is_some() && live_photo_output == LivePhotoOutput::Pvt;
        let output = output_dir.join(format!(
            "{basename}.{}",
            if package { "pvt" } else { "heic" }
        ));
        let output_video = input_video.as_ref().map(|_| {
            if package {
                output.join(format!("{basename}.mov"))
            } else {
                output.with_extension("mov")
            }
        });
        if destinations.insert(output.clone(), input.clone()).is_some() {
            return Err(failure("output naming collision"));
        }
        items.push(HdrLookItem {
            input,
            output,
            input_video,
            output_video,
        });
    }
    if let Some(missing) = requested_movies.difference(&assigned_movies).next() {
        return Err(failure(format!(
            "no companion HEIC/HEIF for {}",
            missing.display()
        )));
    }
    Ok(HdrLookPlan {
        schema_version: SCHEMA_VERSION,
        output_dir,
        de_ltm,
        hdr_upconvert,
        live_photo_output,
        max_edge,
        items,
    })
}

pub fn render_hdr_look(
    plan: &HdrLookPlan,
    adapter: Option<&Path>,
    progress: impl FnMut(usize, &HdrLookResult),
) -> Result<HdrLookReceipt> {
    let mode = plan_hdr_look_mode(plan.de_ltm, plan.hdr_upconvert).map_err(failure)?;
    execute(
        plan,
        |item, output| {
            fs::create_dir(output).map_err(io)?;
            let original = if let Some(video) = &item.input_video {
                stage_live_source(&item.input, video, output)?
            } else {
                item.input.clone()
            };
            match mode {
                HdrLookMode::DeLtm => de_ltm_photo(&original, output, plan.max_edge, adapter)?,
                HdrLookMode::PreserveGainMap => copy_gain_map_photo(&original, output, adapter)?,
            }
            if item.input_video.is_some() {
                render_video(&original, output, mode, adapter).map(Some)
            } else {
                Ok(None)
            }
        },
        progress,
    )
}

fn stage_live_source(image: &Path, video: &Path, dir: &Path) -> Result<PathBuf> {
    let photo = fs::read(image).map_err(io)?;
    let movie = fs::read(video).map_err(io)?;
    crate::validation::validate_apple_pair_bytes(&photo, &movie)?;
    let original = dir.join("original.heic");
    fs::write(&original, photo).map_err(io)?;
    fs::write(dir.join("original.mov"), movie).map_err(io)?;
    Ok(original)
}

#[cfg(target_os = "macos")]
fn render_video(
    photo: &Path,
    dir: &Path,
    mode: HdrLookMode,
    adapter: Option<&Path>,
) -> Result<HdrLookVideoReceipt> {
    let adapter =
        adapter.ok_or_else(|| failure("Live Photo HLG requires the XDRemux Apple adapter"))?;
    live::render(photo, dir, mode, adapter)
}

#[cfg(not(target_os = "macos"))]
fn render_video(
    _photo: &Path,
    _dir: &Path,
    _mode: HdrLookMode,
    _adapter: Option<&Path>,
) -> Result<HdrLookVideoReceipt> {
    Err(failure(
        "Live Photo HLG requires Apple silicon and macOS 27 or newer",
    ))
}

#[cfg(target_os = "macos")]
fn de_ltm_photo(input: &Path, output: &Path, max_edge: u32, adapter: Option<&Path>) -> Result<()> {
    let adapter = adapter.ok_or_else(|| failure("De-LTM requires the XDRemux Apple adapter"))?;
    route_a::render(input, output, max_edge, adapter)
}

#[cfg(not(target_os = "macos"))]
fn de_ltm_photo(
    _input: &Path,
    _output: &Path,
    _max_edge: u32,
    _adapter: Option<&Path>,
) -> Result<()> {
    Err(failure(
        "De-LTM requires Apple silicon and macOS 27 or newer",
    ))
}

fn copy_gain_map_photo(input: &Path, output: &Path, adapter: Option<&Path>) -> Result<()> {
    let source = fs::read(input).map_err(io)?;
    match xdremux_heif::validate_gain_map_semantics(&source) {
        Ok(iso) => {
            let gain = iso.structure;
            let raster = xdremux_codec::LibHeifProvider::new()
                .decode_coded_item_normalized(&source, gain.gain_map_item_id, gain.channel_count)
                .map_err(|e| RuntimeError::external("source ISO Gain Map cannot be decoded", e))?;
            if (raster.width, raster.height) != (gain.width, gain.height) {
                return Err(failure(
                    "source ISO Gain Map decoded with incorrect dimensions",
                ));
            }
        }
        Err(iso) => {
            if !xdremux_heif::has_legacy_apple_gain_map(&source).unwrap_or(false) {
                return Err(failure(format!(
                    "source has no valid ISO or Apple HDR Gain Map: {iso}"
                )));
            }
            check_legacy_apple_gain_map(&source, output, adapter)?;
        }
    }
    fs::write(output.join("hdr.heic"), &source).map_err(io)
}

#[cfg(target_os = "macos")]
fn check_legacy_apple_gain_map(source: &[u8], dir: &Path, adapter: Option<&Path>) -> Result<()> {
    let adapter = adapter.ok_or_else(|| {
        failure("validating a legacy Apple HDR Gain Map requires the XDRemux Apple adapter")
    })?;
    let snapshot = dir.join("source.heic");
    fs::write(&snapshot, source).map_err(io)?;
    let observed = crate::apple_adapter::AppleAdapterClient::new(adapter).styles_primitive(
        &serde_json::json!({
            "schema_version": 2,
            "operation": "imageio-read-legacy-gain-map",
            "input_path": snapshot
        }),
    )?;
    let positive = |key: &str| observed[key].as_u64().is_some_and(|n| n > 0);
    if !positive("width")
        || !positive("height")
        || !positive("byte_count")
        || observed["headroom"]
            .as_f64()
            .is_none_or(|ratio| ratio <= 1.)
    {
        return Err(failure("source has no valid legacy Apple HDR Gain Map"));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn check_legacy_apple_gain_map(_source: &[u8], _dir: &Path, _adapter: Option<&Path>) -> Result<()> {
    Err(failure(
        "validating a legacy Apple HDR Gain Map requires Apple silicon and macOS 27 or newer",
    ))
}

fn execute(
    plan: &HdrLookPlan,
    mut renderer: impl FnMut(&HdrLookItem, &Path) -> Result<Option<HdrLookVideoReceipt>>,
    mut progress: impl FnMut(usize, &HdrLookResult),
) -> Result<HdrLookReceipt> {
    validate_destination(&plan.output_dir.join("planned-output"))?;
    fs::create_dir_all(&plan.output_dir).map_err(io)?;
    let mut results = Vec::new();
    for (index, item) in plan.items.iter().enumerate() {
        let result = publish_item(item, &plan.output_dir, &mut renderer);
        let (video, error) = match result {
            Ok(video) => (video, None),
            Err(error) => (None, Some(error.to_string())),
        };
        let row = HdrLookResult {
            item: item.clone(),
            status: if error.is_none() {
                HdrLookStatus::Success
            } else {
                HdrLookStatus::Failed
            },
            video,
            error,
        };
        progress(index, &row);
        results.push(row);
    }
    Ok(HdrLookReceipt {
        schema_version: SCHEMA_VERSION,
        command: "hdr-look",
        output_dir: plan.output_dir.clone(),
        de_ltm: plan.de_ltm,
        hdr_upconvert: plan.hdr_upconvert,
        live_photo_output: plan.live_photo_output,
        max_edge: plan.max_edge,
        failures: results
            .iter()
            .filter(|r| r.status == HdrLookStatus::Failed)
            .count(),
        results,
    })
}

fn publish_item(
    item: &HdrLookItem,
    parent: &Path,
    renderer: &mut impl FnMut(&HdrLookItem, &Path) -> Result<Option<HdrLookVideoReceipt>>,
) -> Result<Option<HdrLookVideoReceipt>> {
    validate_destination(&item.output)?;
    if fs::symlink_metadata(&item.output).is_ok() {
        return Err(failure(format!(
            "output already exists: {}",
            item.output.display()
        )));
    }
    if let Some(video) = item
        .output_video
        .as_ref()
        .filter(|path| fs::symlink_metadata(path).is_ok())
    {
        return Err(failure(format!(
            "output already exists: {}",
            video.display()
        )));
    }
    let scratch = tempfile::Builder::new()
        .prefix(".hdr-look-")
        .tempdir_in(parent)
        .map_err(io)?;
    let render = scratch.path().join("render");
    let video_receipt = renderer(item, &render)?;
    let image = render.join("hdr.heic");
    if let Some(video) = &item.output_video {
        let rendered_video = render.join("hdr.mov");
        let still_bytes = fs::read(&image).map_err(io)?;
        let movie_bytes = fs::read(&rendered_video).map_err(io)?;
        crate::validation::validate_apple_pair_bytes(&still_bytes, &movie_bytes)?;
        validate_destination(&item.output)?;
        if pvt(&item.output) {
            crate::live_photo_package::publish_heif_members(
                &still_bytes,
                &movie_bytes,
                &item.output,
            )?;
        } else {
            validate_destination(video)?;
            fs::File::open(&image)
                .and_then(|file| file.sync_all())
                .map_err(io)?;
            fs::File::open(&rendered_video)
                .and_then(|file| file.sync_all())
                .map_err(io)?;
            xdremux_motion_photo::publish_live_photo_pair(
                &image,
                &rendered_video,
                &item.output,
                video,
            )
            .map_err(|e| RuntimeError::external("HDR look pair publication", e))?;
        }
        return Ok(video_receipt);
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&image)
        .map_err(io)?
        .sync_all()
        .map_err(io)?;
    validate_destination(&item.output)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    crate::live_photo_package::rename_exclusive(&image, &item.output).map_err(io)?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fs::hard_link(&image, &item.output).map_err(io)?;
    Ok(video_receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn output_must_not_create_entries_inside_an_existing_pvt() {
        let t = tempfile::tempdir().unwrap();
        let input = t.path().join("source.heic");
        fs::write(&input, b"source").unwrap();
        let package = t.path().join("capture.pvt");
        fs::create_dir(&package).unwrap();
        fs::write(package.join("metadata.plist"), b"existing").unwrap();
        let output = package.join("new");
        assert!(plan_hdr_look(
            std::slice::from_ref(&input),
            Some(&output),
            false,
            true,
            true,
            0
        )
        .is_err());
        let mut plan = plan_hdr_look(
            &[input],
            Some(&t.path().join("results")),
            false,
            true,
            true,
            0,
        )
        .unwrap();
        plan.output_dir = output.clone();
        assert!(execute(&plan, |_, _| panic!("must not render"), |_, _| {}).is_err());
        assert!(!output.exists());
        assert_eq!(fs::read_dir(package).unwrap().count(), 1);
        let new_package = t.path().join("future.PVT");
        let fresh = plan_hdr_look(
            &plan
                .items
                .iter()
                .map(|item| item.input.clone())
                .collect::<Vec<_>>(),
            Some(&new_package.join("interior")),
            false,
            true,
            true,
            0,
        );
        assert!(fresh.is_err());
        assert!(!new_package.exists());
    }

    #[test]
    fn discovery_is_read_only_deduplicated_recursive_and_avoids_outputs() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("原图 with spaces");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("same.HEIC"), b"source").unwrap();
        fs::write(root.join("ignore.jpg"), b"jpeg").unwrap();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/same.HEIC"), b"other").unwrap();
        fs::create_dir(root.join("old.hdr-look")).unwrap();
        fs::write(root.join("old.hdr-look/hdr.heic"), b"generated").unwrap();
        fs::write(root.join("old.8x.HDR-LOOK.HEIC"), b"generated").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        fs::create_dir(root.join("example.pvt")).unwrap();
        fs::write(root.join("example.pvt/image.heic"), b"package").unwrap();
        let out = t.path().join("new");
        let shallow = plan_hdr_look(
            std::slice::from_ref(&root),
            Some(&out),
            false,
            true,
            true,
            0,
        )
        .unwrap();
        assert_eq!(shallow.items.len(), 1);
        let plan = plan_hdr_look(
            &[root.clone(), root.join("same.HEIC")],
            Some(&out),
            true,
            true,
            true,
            0,
        )
        .unwrap();
        assert_eq!(plan.items.len(), 2);
        assert_ne!(plan.items[0].output, plan.items[1].output);
        assert!(!out.exists());
        assert!(plan_hdr_look(&[root], Some(&out), true, false, false, 0).is_err());
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn batch_continues_after_failure_and_retains_only_photos() {
        let t = tempfile::tempdir().unwrap();
        let inputs = t.path().join("inputs");
        fs::create_dir(&inputs).unwrap();
        fs::write(inputs.join("a.heic"), b"a").unwrap();
        fs::write(inputs.join("b.heic"), b"b").unwrap();
        let out = t.path().join("results");
        let plan = plan_hdr_look(
            std::slice::from_ref(&inputs),
            Some(&out),
            true,
            true,
            true,
            0,
        )
        .unwrap();
        let receipt = execute(
            &plan,
            |item, dest| {
                fs::create_dir(dest).unwrap();
                fs::write(dest.join("partial.exr"), b"temporary").unwrap();
                if item.input.file_name().unwrap() == "a.heic" {
                    return Err(failure("injected renderer failure"));
                }
                fs::write(dest.join("hdr.heic"), b"encoded").unwrap();
                fs::write(dest.join("report.json"), b"temporary report").unwrap();
                Ok(None)
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(receipt.failures, 1);
        assert!(!plan.items[0].output.exists());
        assert_eq!(fs::read(&plan.items[1].output).unwrap(), b"encoded");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
        fs::write(&plan.items[0].output, b"existing").unwrap();
        let again = execute(
            &plan,
            |_, _| panic!("existing output must not reach the renderer"),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(again.failures, 2);
        assert_eq!(fs::read(&plan.items[1].output).unwrap(), b"encoded");
        assert_eq!(fs::read(&plan.items[0].output).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
        assert_eq!(fs::read(inputs.join("a.heic")).unwrap(), b"a");
        assert_eq!(fs::read(inputs.join("b.heic")).unwrap(), b"b");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn publication_race_preserves_destination_and_cleans_temporary_files() {
        let t = tempfile::tempdir().unwrap();
        let input = t.path().join("source.heic");
        fs::write(&input, b"source").unwrap();
        let out = t.path().join("out");
        let plan = plan_hdr_look(&[input], Some(&out), false, true, true, 0).unwrap();
        let receipt = execute(
            &plan,
            |_, dest| {
                fs::create_dir(dest).unwrap();
                fs::write(dest.join("hdr.heic"), b"new").unwrap();
                fs::write(&plan.items[0].output, b"concurrent output").unwrap();
                Ok(None)
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(receipt.failures, 1);
        assert_eq!(
            fs::read(&plan.items[0].output).unwrap(),
            b"concurrent output"
        );
        assert_eq!(fs::read_dir(out).unwrap().count(), 1);
    }

    #[test]
    fn live_photo_plans_mixed_directory_with_pair_and_pvt_destinations() {
        let t = tempfile::tempdir().unwrap();
        let capture = t.path().join("input");
        fs::create_dir(&capture).unwrap();
        fs::write(capture.join("Capture.HEIC"), b"still").unwrap();
        fs::write(capture.join("capture.MOV"), b"movie").unwrap();
        fs::write(capture.join("other.heic"), b"standalone").unwrap();
        fs::write(
            capture.join("unpaired.mov"),
            b"outside the requested formats",
        )
        .unwrap();
        let output = t.path().join("out");
        for format in [LivePhotoOutput::Pair, LivePhotoOutput::Pvt] {
            let plan = plan_hdr_look_with_live_output(
                std::slice::from_ref(&capture),
                Some(&output),
                false,
                true,
                true,
                0,
                format,
            )
            .unwrap();
            assert_eq!(plan.items.len(), 2);
            let live = plan
                .items
                .iter()
                .find(|item| item.input_video.is_some())
                .unwrap();
            assert!(live.input_video.as_ref().unwrap().ends_with("capture.MOV"));
            let video = live.output_video.as_ref().unwrap();
            if format == LivePhotoOutput::Pvt {
                assert!(pvt(&live.output));
                assert_eq!(video.parent(), Some(live.output.as_path()));
            } else {
                assert_eq!(video, &live.output.with_extension("mov"));
            }
            assert!(!output.exists());
        }
        let plan = plan_hdr_look(
            &[capture.join("capture.MOV")],
            Some(&output),
            false,
            true,
            true,
            0,
        )
        .unwrap();
        assert_eq!(plan.items.len(), 1);
        assert!(plan.items[0].input.ends_with("Capture.HEIC"));
    }

    #[test]
    fn hdr_look_status_preserves_wire_values_and_rejects_unknown_values() {
        assert_eq!(
            serde_json::to_string(&HdrLookStatus::Success).unwrap(),
            "\"success\""
        );
        assert_eq!(
            serde_json::to_string(&HdrLookStatus::Failed).unwrap(),
            "\"failed\""
        );
        assert_eq!(
            serde_json::from_str::<HdrLookStatus>("\"success\"").unwrap(),
            HdrLookStatus::Success
        );
        assert_eq!(
            serde_json::from_str::<HdrLookStatus>("\"failed\"").unwrap(),
            HdrLookStatus::Failed
        );
        assert!(serde_json::from_str::<HdrLookStatus>("\"partial\"").is_err());
    }
}
