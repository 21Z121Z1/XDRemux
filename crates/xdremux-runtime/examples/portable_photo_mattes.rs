#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use xdremux_codec::{EncodedHevcResource, LibHeifProvider, Raster8, RasterPixelFormat};
use xdremux_engine::{AppleL8Mask, AppleSemanticRole, AppleStyleSceneScores};
use xdremux_heif::{
    attach_portable_semantic_mattes, validate_gain_map_semantics, AppleSemanticMatteRole,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn publish_new(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
    let mut temporary = tempfile::NamedTempFile::new_in(parent.unwrap_or(Path::new(".")))?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(path)?;
    Ok(())
}

fn preview(source: &[u8], output: &Path) -> Result<()> {
    let raster = LibHeifProvider::new().decode_sdr_display_rgb8(source)?;
    let geometry = xdremux_heif::primary_coded_geometry(source)?;
    let expected = if geometry.quarter_turns_ccw & 1 == 1 {
        (geometry.height, geometry.width)
    } else {
        (geometry.width, geometry.height)
    };
    if (raster.width, raster.height) != expected {
        return Err("decoded preview does not cover the full primary extent".into());
    }
    let row_bytes = raster.width as usize * 3;
    let mut ppm = format!("P6\n{} {}\n255\n", raster.width, raster.height).into_bytes();
    for row in raster.data.chunks_exact(raster.bytes_per_row) {
        ppm.extend_from_slice(&row[..row_bytes]);
    }
    publish_new(output, &ppm)
}

#[derive(Deserialize)]
struct MattePlan {
    width: u32,
    height: u32,
    roles: Vec<MatteRole>,
    scene_logits: Option<SceneLogits>,
}

#[derive(Deserialize)]
struct SceneLogits {
    food: f64,
    sunset: f64,
    indoor: f64,
    outdoor: f64,
}

impl SceneLogits {
    fn relative_scores(self) -> Result<AppleStyleSceneScores> {
        let logits = [self.food, self.sunset, self.indoor, self.outdoor];
        if logits.iter().any(|x| !x.is_finite()) {
            return Err("scene logits must be finite".into());
        }
        // Candidate cross-prompt scores are used only in this experiment.
        let peak = logits.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let weights = logits.map(|value| (value - peak).exp());
        let sum = weights.iter().sum::<f64>();
        let [food, sunset, indoor, outdoor] = weights.map(|value| value / sum);
        Ok(AppleStyleSceneScores {
            food,
            sunset,
            indoor,
            outdoor,
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MatteRole {
    Person,
    Skin,
    Hair,
    Teeth,
    Glasses,
    Sky,
}

impl MatteRole {
    fn resource(self) -> (AppleSemanticMatteRole, &'static str) {
        use AppleSemanticMatteRole as Role;
        match self {
            Self::Person => (Role::PortraitEffects, "person.l8"),
            Self::Skin => (Role::Skin, "skin.l8"),
            Self::Hair => (Role::Hair, "hair.l8"),
            Self::Teeth => (Role::Teeth, "teeth.l8"),
            Self::Glasses => (Role::Glasses, "glasses.l8"),
            Self::Sky => (Role::Sky, "sky.l8"),
        }
    }

    fn semantic_role(self) -> AppleSemanticRole {
        match self {
            Self::Person => AppleSemanticRole::Person,
            Self::Sky => AppleSemanticRole::Sky,
            Self::Skin => AppleSemanticRole::Skin,
            Self::Hair => AppleSemanticRole::Hair,
            Self::Teeth => AppleSemanticRole::Teeth,
            Self::Glasses => AppleSemanticRole::Glasses,
        }
    }
}

fn load_mattes(directory: &Path) -> Result<(MattePlan, Vec<(MatteRole, Raster8)>)> {
    let plan: MattePlan = serde_json::from_slice(&fs::read(directory.join("mattes.json"))?)?;
    if !(1..=6).contains(&plan.roles.len())
        || plan.width == 0
        || plan.height == 0
        || plan.width.max(plan.height) > 1024
    {
        return Err("invalid inference matte set or grid".into());
    }
    let mut mattes = Vec::with_capacity(plan.roles.len());
    for &role in &plan.roles {
        let (_, file) = role.resource();
        let path = directory.join(file);
        if path.metadata()?.len() != u64::from(plan.width) * u64::from(plan.height) {
            return Err(format!("matte byte count does not match its grid: {file}").into());
        }
        let raster = Raster8::new(
            plan.width,
            plan.height,
            plan.width as usize,
            RasterPixelFormat::Mono8,
            fs::read(path)?,
        )?;
        mattes.push((role, raster));
    }
    Ok((plan, mattes))
}

fn assemble(source: &[u8], directory: &Path, output: &Path) -> Result<()> {
    let (_, mattes) = load_mattes(directory)?;
    let semantic_hdr = validate_gain_map_semantics(source)?;
    let provider = LibHeifProvider::new();
    let mattes = mattes
        .into_iter()
        .map(|(role, raster)| {
            let encoded = provider.encode_lossless_matte_heif(&raster)?;
            Ok((role.resource().0, raster, encoded))
        })
        .collect::<Result<Vec<_>>>()?;
    let encoded = mattes
        .iter()
        .map(|(role, _, carrier)| (*role, carrier.as_slice()))
        .collect::<Vec<_>>();
    let assembly = attach_portable_semantic_mattes(source, &encoded)?;
    if validate_gain_map_semantics(&assembly.bytes)? != semantic_hdr {
        return Err("semantic assembly changed HDR gain-map facts".into());
    }
    for (role, expected, _) in mattes {
        let item = assembly.matte_ids[&role];
        let observed =
            provider.decode_item_raster(&assembly.bytes, item, RasterPixelFormat::Mono8)?;
        if observed != expected {
            return Err(format!("assembled {role:?} matte samples changed").into());
        }
    }
    publish_new(output, &assembly.bytes)
}

fn styles_state(source: &[u8], directory: &Path, output: &Path) -> Result<()> {
    let (plan, mattes) = load_mattes(directory)?;
    let scores = plan
        .scene_logits
        .ok_or("styles state requires per-photo scene logits")?
        .relative_scores()?;
    let mut masks = BTreeMap::new();
    for (role, raster) in mattes {
        let matte = AppleL8Mask::new(raster.width, raster.height, raster.data)?;
        if masks.insert(role.semantic_role(), matte).is_some() {
            return Err("duplicate Styles semantic observation".into());
        }
    }
    let state = xdremux_runtime::derive_portable_styles_state(source, &masks, scores)?;
    publish_new(&output.join("styles.bplist"), &state.property_list)?;
    publish_new(
        &output.join("linear-thumbnail.rgb16le"),
        &state.thumbnail_codes,
    )?;
    println!(
        "{}",
        serde_json::json!({
            "thumbnail_width": state.thumbnail_width,
            "thumbnail_height": state.thumbnail_height,
            "scene_scores": {"food": scores.food, "sunset": scores.sunset, "indoor": scores.indoor, "outdoor": scores.outdoor},
        })
    );
    Ok(())
}

fn assemble_styles(source: &[u8], directory: &Path, output: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Size {
        width: u32,
        height: u32,
    }
    let encoded = directory.join("main10");
    let size: Size = serde_json::from_slice(&fs::read(encoded.join("encoding.json"))?)?;
    let thumbnail = EncodedHevcResource {
        payload: fs::read(encoded.join("thumbnail.hvc1"))?,
        hvcc: fs::read(encoded.join("thumbnail.hvcc"))?,
        width: size.width,
        height: size.height,
    };
    let bytes = xdremux_runtime::assemble_portable_styles_candidate(
        source,
        &fs::read(directory.join("styles.bplist"))?,
        &thumbnail,
    )?;
    publish_new(output, &bytes)
}

fn portrait_reference(source: &[u8], directory: &Path) -> Result<()> {
    let reference = xdremux_runtime::prepare_oppo_portrait_reference(source)?;
    let disparity = reference.disparity;
    publish_new(&directory.join("source.jpg"), &reference.base_jpeg)?;
    publish_new(&directory.join("disparity.f16"), &disparity.pixels_le_f16)?;
    publish_new(&directory.join("focus.xmp"), &reference.focus_xmp)?;
    println!(
        "{}",
        serde_json::json!({
            "width": disparity.width,
            "height": disparity.height,
            "span": disparity.near - disparity.far,
            "focus_disparity": reference.focus_disparity,
        })
    );
    Ok(())
}

fn portrait_carrier(source: &[u8], directory: &Path) -> Result<()> {
    let prepared = xdremux_runtime::prepare_portable_oppo_portrait(source)?;
    publish_new(&directory.join("portrait-carrier.heic"), &prepared.carrier)?;
    publish_new(&directory.join("disparity.heic"), &prepared.disparity_heif)?;
    publish_new(
        &directory.join("disparity.l8"),
        &prepared.disparity_samples.data,
    )?;
    publish_new(&directory.join("disparity.xmp"), &prepared.disparity_xmp)?;
    publish_new(
        &directory.join("disparity-range.json"),
        &serde_json::to_vec(&prepared.disparity_range)?,
    )?;
    publish_new(&directory.join("focus.xmp"), &prepared.focus_xmp)?;
    println!(
        "{}",
        serde_json::json!({
            "width": prepared.disparity_samples.width,
            "height": prepared.disparity_samples.height,
            "disparity_range": prepared.disparity_range,
            "max_disparity_error": prepared.max_disparity_error,
        })
    );
    Ok(())
}

fn assemble_portrait(source: &[u8], directory: &Path, output: &Path) -> Result<()> {
    let disparity_heif = fs::read(directory.join("disparity.heic"))?;
    let geometry = xdremux_heif::primary_coded_geometry(&disparity_heif)?;
    let (bytes, depth_id) = xdremux_heif::attach_portable_portrait_disparity(
        source,
        &disparity_heif,
        &fs::read(directory.join("disparity.xmp"))?,
        serde_json::from_slice(&fs::read(directory.join("disparity-range.json"))?)?,
    )?;
    if validate_gain_map_semantics(source)? != validate_gain_map_semantics(&bytes)?
        || xdremux_heif::primary_image_signature(source)?
            != xdremux_heif::primary_image_signature(&bytes)?
        || xdremux_heif::extract_gain_map_hevc_resources(source)?
            != xdremux_heif::extract_gain_map_hevc_resources(&bytes)?
    {
        return Err("Portrait assembly changed the HDR resources".into());
    }
    let expected = fs::read(directory.join("disparity.l8"))?;
    let observed = LibHeifProvider::new().decode_coded_item_normalized(&bytes, depth_id, 1)?;
    if observed.bit_depth != 8
        || (observed.width, observed.height) != (geometry.width, geometry.height)
        || observed.samples.len() != expected.len()
        || !observed
            .samples
            .iter()
            .zip(expected)
            .all(|(&sample, code)| sample == f32::from(code) / 255.0)
    {
        return Err("assembled disparity samples did not round-trip".into());
    }
    publish_new(output, &bytes)
}

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, input, output] if command == "preview" => {
            preview(&fs::read(input)?, Path::new(output))
        }
        [command, input, directory, output] if command == "assemble" => {
            assemble(&fs::read(input)?, Path::new(directory), Path::new(output))
        }
        [command, input, directory, output] if command == "styles-state" => {
            styles_state(&fs::read(input)?, Path::new(directory), Path::new(output))
        }
        [command, input, directory, output] if command == "assemble-styles" => {
            assemble_styles(&fs::read(input)?, Path::new(directory), Path::new(output))
        }
        [command, input, directory] if command == "portrait-reference" => {
            portrait_reference(&fs::read(input)?, Path::new(directory))
        }
        [command, input, directory] if command == "portrait-carrier" => {
            portrait_carrier(&fs::read(input)?, Path::new(directory))
        }
        [command, input, directory, output] if command == "assemble-portrait" => {
            assemble_portrait(&fs::read(input)?, Path::new(directory), Path::new(output))
        }
        _ => Err(concat!(
            "usage: portable_photo_mattes preview INPUT OUTPUT | assemble INPUT MATTES_DIR OUTPUT",
            " | styles-state INPUT MATTES_DIR WORK_DIR",
            " | assemble-styles SEMANTIC_HEIF STATE_DIR OUTPUT",
            " | portrait-reference OPPO_PORTRAIT WORK_DIR",
            " | portrait-carrier OPPO_PORTRAIT WORK_DIR",
            " | assemble-portrait SEMANTIC_HEIF WORK_DIR OUTPUT",
        )
        .into()),
    }
}
