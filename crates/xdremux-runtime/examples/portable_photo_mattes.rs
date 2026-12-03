#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use xdremux_codec::{LibHeifProvider, Raster8, RasterPixelFormat};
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
}

fn assemble(source: &[u8], directory: &Path, output: &Path) -> Result<()> {
    let plan: MattePlan = serde_json::from_slice(&fs::read(directory.join("mattes.json"))?)?;
    if !(1..=6).contains(&plan.roles.len())
        || plan.width == 0
        || plan.height == 0
        || plan.width.max(plan.height) > 1024
    {
        return Err("invalid inference matte set or grid".into());
    }
    let semantic_hdr = validate_gain_map_semantics(source)?;
    let provider = LibHeifProvider::new();
    let mut mattes = Vec::with_capacity(plan.roles.len());
    for role in plan.roles {
        let (role, file) = role.resource();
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
        let encoded = provider.encode_lossless_matte_heif(&raster)?;
        mattes.push((role, raster, encoded));
    }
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

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, input, output] if command == "preview" => {
            preview(&fs::read(input)?, Path::new(output))
        }
        [command, input, directory, output] if command == "assemble" => {
            assemble(&fs::read(input)?, Path::new(directory), Path::new(output))
        }
        _ => Err(
            "usage: portable_photo_mattes preview INPUT OUTPUT | assemble INPUT MATTES_DIR OUTPUT"
                .into(),
        ),
    }
}
