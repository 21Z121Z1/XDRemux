//! Discovery and exclusive publication for the user-facing Styles HDR look.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use xdremux_engine::{plan_hdr_look_mode, HdrLookMode};

use crate::{Result, RuntimeError};

#[cfg(target_os = "macos")]
mod route_a;

const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize)]
pub struct HdrLookItem {
    pub input: PathBuf,
    pub output: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct HdrLookPlan {
    pub schema_version: u32,
    pub output_dir: PathBuf,
    pub de_ltm: bool,
    pub hdr_upconvert: bool,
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
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HdrLookReceipt {
    pub schema_version: u32,
    pub command: &'static str,
    pub output_dir: PathBuf,
    pub de_ltm: bool,
    pub hdr_upconvert: bool,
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
fn generated(path: &Path) -> bool {
    path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        s.starts_with('.')
            || lower.ends_with(".reconstructed")
            || lower.ends_with(".hdr-look")
            || lower.ends_with(".hdr-look.heic")
    })
}
fn pvt(path: &Path) -> bool {
    path.extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("pvt"))
}

fn validate_destination(path: &Path) -> Result<()> {
    if path.ancestors().any(pvt) {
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
        if kind.is_file() && supported(&path) {
            inputs.insert(fs::canonicalize(path).map_err(io)?);
        } else if kind.is_dir() && recursive {
            discover(&path, true, output, inputs)?;
        }
    }
    Ok(())
}

/// Read-only discovery. No native adapter, output reservation or media write.
pub fn plan_hdr_look(
    paths: &[PathBuf],
    output: Option<&Path>,
    recursive: bool,
    de_ltm: bool,
    hdr_upconvert: bool,
    max_edge: u32,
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
    for root in roots {
        if root.is_file() && supported(&root) {
            inputs.insert(root);
        } else if root.is_dir() && !pvt(&root) {
            discover(&root, recursive, &output_dir, &mut inputs)?;
        } else {
            return Err(failure(format!(
                "expected a HEIC/HEIF photo or directory: {}",
                root.display()
            )));
        }
    }
    if inputs.is_empty() {
        return Err(failure("no HEIC/HEIF photos found"));
    }
    let mut destinations = BTreeMap::new();
    let mut items = Vec::new();
    for input in inputs {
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
        let output = output_dir.join(format!("{name}.{}.hdr-look.heic", &hash[..12]));
        if destinations.insert(output.clone(), input.clone()).is_some() {
            return Err(failure("output naming collision"));
        }
        items.push(HdrLookItem { input, output });
    }
    Ok(HdrLookPlan {
        schema_version: SCHEMA_VERSION,
        output_dir,
        de_ltm,
        hdr_upconvert,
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
        |input, output| {
            fs::create_dir(output).map_err(io)?;
            match mode {
                HdrLookMode::DeLtm => de_ltm_photo(input, output, plan.max_edge, adapter),
                HdrLookMode::PreserveGainMap => copy_gain_map_photo(input, output, adapter),
            }
        },
        progress,
    )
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
    mut renderer: impl FnMut(&Path, &Path) -> Result<()>,
    mut progress: impl FnMut(usize, &HdrLookResult),
) -> Result<HdrLookReceipt> {
    validate_destination(&plan.output_dir.join("planned-output"))?;
    fs::create_dir_all(&plan.output_dir).map_err(io)?;
    let mut results = Vec::new();
    for (index, item) in plan.items.iter().enumerate() {
        let result = publish_item(item, &plan.output_dir, &mut renderer);
        let row = HdrLookResult {
            item: item.clone(),
            status: if result.is_ok() {
                HdrLookStatus::Success
            } else {
                HdrLookStatus::Failed
            },
            error: result.err().map(|e| e.to_string()),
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
    renderer: &mut impl FnMut(&Path, &Path) -> Result<()>,
) -> Result<()> {
    validate_destination(&item.output)?;
    if fs::symlink_metadata(&item.output).is_ok() {
        return Err(failure(format!(
            "output already exists: {}",
            item.output.display()
        )));
    }
    let scratch = tempfile::Builder::new()
        .prefix(".hdr-look-")
        .tempdir_in(parent)
        .map_err(io)?;
    let render = scratch.path().join("render");
    renderer(&item.input, &render)?;
    let image = render.join("hdr.heic");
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
    Ok(())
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
            |input, dest| {
                fs::create_dir(dest).unwrap();
                fs::write(dest.join("partial.exr"), b"temporary").unwrap();
                if input.file_name().unwrap() == "a.heic" {
                    return Err(failure("injected renderer failure"));
                }
                fs::write(dest.join("hdr.heic"), b"encoded").unwrap();
                fs::write(dest.join("report.json"), b"temporary report").unwrap();
                Ok(())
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
                Ok(())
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
