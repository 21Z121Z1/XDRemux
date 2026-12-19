//! A single DNG snapshot supplies both the camera reference and the JPEG
//! carrier. No intermediate HEIC is ever published.
use super::{
    encode_linear_thumbnail, guide_statistics, luminance, mask_mean, resize_semantic_matte,
    scene_rgb_from_native, srgb_decode, validate_maker_apple_properties, LinearThumbnailCodes,
};
use crate::apple_adapter::texture::{TextureExistingReadbackRequest, TexturePerson};
use crate::infer_client::PortableInferConfig;
use crate::portable_texture::{generate_and_assemble_for_dng_preview, DngPreviewTextureInput};
use crate::{apple_adapter::AppleAdapterClient, publication_parent, Result, RuntimeError};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use xdremux_codec::{
    EncodedHevcResource, GainMapTileEncodeRequest, JpegRasterDecodeRequest, LibHeifProvider,
    Raster8, RasterPixelFormat, ZuneJpegProvider,
};
use xdremux_engine::dng_styles::{
    self, DngPlan, GuideFit, LearnedPair, Rgb, HEIGHT, LEARN_HEIGHT, LEARN_WIDTH, WIDTH,
};
use xdremux_engine::{
    apple_style_light_map, apple_style_maker_apple_dictionary, apple_texture_property_list,
    build_apple_portrait_effects_matte_payload, build_apple_semantic_matte_payload,
    pack_linear_rgba_f16, AppleL8Mask, AppleSemanticRole, AppleStyleLightMapRequest,
    AppleStylePropertyListRequest, RasterDecoder, APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES,
    APPLE_STYLE_BYTE_COUNT,
};
use xdremux_hdr::{apply_iso_gain_sample, IsoGainChannel};
use xdremux_heif::{
    assemble_photographic_styles_heif, derived_tmap_payload, extract_gain_map_hevc_resources,
    extract_style_reconstruction_resources, primary_coded_geometry, primary_image_signature,
    validate_portable_styles_and_texture_heif, PhotographicStylesAssembly,
};

type Mattes = BTreeMap<AppleSemanticRole, AppleL8Mask>;

fn invalid(reason: impl ToString) -> RuntimeError {
    RuntimeError::new("DNG Styles", reason.to_string())
}

fn io(error: std::io::Error) -> RuntimeError {
    RuntimeError::external("DNG Styles filesystem", error)
}

/// Texture Styles backend selected for `dng-styles`.
#[derive(Debug, Clone, Default)]
pub enum DngTextureBackend {
    /// Use the macOS Apple adapter (`XDTextureNative` Vision + CMImaging SPI).
    #[default]
    Apple,
    /// Use the cross-platform `xdremux-infer` ONNX helper plus clean-room CPU
    /// Texture statistics and `libheif` lossless mask assembly.
    Portable(PortableInferConfig),
}

#[derive(Debug, Clone, Default)]
pub struct DngStylesOptions {
    pub texture_backend: DngTextureBackend,
}

#[derive(Debug, Clone, Copy)]
enum TextureValidationMode {
    /// `apple_texture::generate` already verified exact native `XDTextureNative`
    /// readback on the final assembled bytes.
    AlreadyVerifiedByAppleGenerate,
    /// Verify native `XDTextureNative` readback of the clean-room portable
    /// Texture output and confirm the exact person count before publication.
    VerifyNativeReadback { expected_people: usize },
}

pub fn generate_dng_styles(executable: &Path, input: &Path, output: &Path) -> Result<()> {
    generate_dng_styles_with_options(executable, input, output, &DngStylesOptions::default())
}

pub fn generate_dng_styles_with_options(
    executable: &Path,
    input: &Path,
    output: &Path,
    options: &DngStylesOptions,
) -> Result<()> {
    crate::validate_still_output_path(output)?;
    if !output
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("heic"))
    {
        return Err(invalid("expected a new .heic destination"));
    }
    match output.symlink_metadata() {
        Ok(_) => return Err(invalid("destination already exists")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(io(e)),
    }
    if !input.is_file() {
        return Err(invalid("expected a DNG file"));
    }
    let bytes = fs::read(input).map_err(io)?;
    let plan = dng_styles::plan(&bytes).map_err(invalid)?;
    let adapter = AppleAdapterClient::new(executable);
    if !adapter.supports_photographic_styles()? {
        return Err(invalid("Apple Photographic Styles unavailable"));
    }
    let staging = tempfile::Builder::new()
        .prefix(".xdremux-dng-")
        .tempdir_in(publication_parent(output))
        .map_err(io)?;
    let work = staging.path().canonicalize().map_err(io)?;
    let snapshot = work.join("source.dng");
    fs::write(&snapshot, &bytes).map_err(io)?;
    let preview = work.join("preview.jpg");
    fs::write(&preview, plan.primary).map_err(io)?;

    let (raw, temperature) = raw_guide(&adapter, &snapshot, &plan, &work)?;
    let camera = camera_guide(&work, plan.width, plan.height)?;
    let (reference, target) = plan.profile.render(&camera, temperature).map_err(invalid)?;
    let guides = preview_guides(&plan)?;
    let fit = dng_styles::fit_guides(&raw, &reference, &target, &guides.base, &guides.hdr)
        .map_err(invalid)?;
    let (key, residual) = learn(&adapter, &fit.pair, &work)?;
    let delta = LibHeifProvider::new()
        .encode_style_delta(&residual, plan.delta_size())
        .map_err(invalid)?;
    let linear = encode_linear_thumbnail(
        &adapter,
        &work,
        &LinearThumbnailCodes {
            width: WIDTH as u32,
            height: HEIGHT as u32,
            bytes_per_row: (WIDTH * 6) as u32,
            data: fit.thumbnail.iter().flat_map(|v| v.to_le_bytes()).collect(),
        },
        1.,
    )?;
    let masks = vision_masks(&adapter, &preview, plan.orientation)?;
    let primary = encode_primary(&adapter, &preview, &work, &masks, plan.orientation)?;
    let hdr = attach_gain(&primary, &plan, guides.gain)?;
    let resources = Resources {
        hdr: &hdr,
        linear: &linear,
        delta: &delta,
        key: &key,
        fit: &fit,
        base: &guides.base,
        masks: &masks,
    };
    let encoded = resources.assemble_readback(&adapter, &work)?;
    let (textured, texture_validation) = match &options.texture_backend {
        DngTextureBackend::Apple => {
            let styles_path = work.join("styles-for-texture.heic");
            fs::write(&styles_path, &encoded).map_err(io)?;
            let textured = crate::apple_texture::generate(&adapter, &styles_path, &encoded, &work)?;
            (
                textured,
                TextureValidationMode::AlreadyVerifiedByAppleGenerate,
            )
        }
        DngTextureBackend::Portable(infer_config) => {
            let preview_input = DngPreviewTextureInput {
                primary_jpeg: plan.primary,
                expected_width: plan.width,
                expected_height: plan.height,
                orientation: plan.orientation,
                coded_linear_p3_base: &guides.base,
                base_width: WIDTH as u32,
                base_height: HEIGHT as u32,
            };
            let (textured, expected_people) = generate_and_assemble_for_dng_preview(
                &LibHeifProvider::new(),
                &encoded,
                &preview_input,
                infer_config,
                &work,
            )?;
            (
                textured,
                TextureValidationMode::VerifyNativeReadback { expected_people },
            )
        }
    };
    publish(&textured, output, &work, |staged| {
        validate_file(&adapter, staged, &plan, &work, texture_validation)
    })
}

fn publish(
    bytes: &[u8],
    output: &Path,
    work: &Path,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let mut staged = tempfile::Builder::new()
        .suffix(".heic")
        .tempfile_in(work)
        .map_err(io)?;
    staged.write_all(bytes).map_err(io)?;
    staged.as_file().sync_all().map_err(io)?;
    validate(staged.path())?;
    staged.persist_noclobber(output).map_err(|e| io(e.error))?;
    Ok(())
}

fn pixels(path: &Path, width: usize, height: usize) -> Result<Vec<Rgb>> {
    let bytes = fs::read(path).map_err(io)?;
    let raster = scene_rgb_from_native(&bytes, width, height)?;
    Ok(raster.samples.as_chunks::<3>().0.to_vec())
}

fn raw_guide(
    adapter: &AppleAdapterClient,
    source: &Path,
    plan: &DngPlan<'_>,
    work: &Path,
) -> Result<(Vec<Rgb>, f64)> {
    let raster = work.join("raw.f32");
    let response = adapter.styles_primitive(&json!({
        "schema_version":2,"operation":"styles-raw9","input_path":source,
        "output_path":raster,"width":WIDTH,"height":HEIGHT
    }))?;
    if response["raw_width"] != plan.width
        || response["raw_height"] != plan.height
        || response["raster"]["width"] != WIDTH
        || response["raster"]["height"] != HEIGHT
    {
        return Err(invalid(
            "RAW 9 output disagrees with the coded DNG geometry",
        ));
    }
    let temperature = response["temperature"]
        .as_f64()
        .ok_or_else(|| invalid("missing RAW 9 white point"))?;
    Ok((pixels(&raster, WIDTH, HEIGHT)?, temperature))
}

fn camera_guide(work: &Path, width: u32, height: u32) -> Result<Vec<Rgb>> {
    // Unrotated 16-bit AHD in camera space with unit multipliers. Decode the
    // private snapshot only. LibRaw must never generate names next to the input.
    crate::tool_process::run_tool(
        Command::new("dcraw_emu").current_dir(work).args([
            "-4",
            "-o",
            "0",
            "-M",
            "-r",
            "1",
            "1",
            "1",
            "1",
            "-t",
            "0",
            "-q",
            "3",
            "-H",
            "0",
            "-c",
            "0",
            "-Z",
            "camera.ppm",
            "source.dng",
        ]),
        "DNG Styles requires LibRaw dcraw_emu",
        Duration::from_secs(180),
    )?;
    let ppm = work.join("camera.ppm");
    let file = fs::File::open(&ppm).map_err(io)?;
    let header = format!("P6\n{width} {height}\n65535\n");
    if file.metadata().map_err(io)?.len()
        != header.len() as u64 + u64::from(width) * u64::from(height) * 6
    {
        return Err(invalid("incorrect LibRaw camera raster length"));
    }
    let mut reader = BufReader::new(file);
    let mut prefix = vec![0; header.len()];
    reader.read_exact(&mut prefix).map_err(io)?;
    if prefix != header.as_bytes() {
        return Err(invalid(
            "unexpected LibRaw camera raster format or dimensions",
        ));
    }
    let (w, h) = (width as usize / 8, height as usize / 8);
    let mut data = Vec::with_capacity(w * h);
    let row = width as usize * 6;
    let mut strip = vec![0; 8 * row];
    for _ in 0..h {
        reader.read_exact(&mut strip).map_err(io)?;
        for x in 0..w {
            let mut sum = [0u32; 3];
            for line in strip.chunks_exact(row) {
                for rgb in line[x * 48..x * 48 + 48].as_chunks::<6>().0 {
                    for (value, word) in sum.iter_mut().zip(rgb.as_chunks::<2>().0) {
                        *value += u32::from(u16::from_be_bytes(*word));
                    }
                }
            }
            data.push(sum.map(|v| ((v + 32) / 64) as f32 / 65535.));
        }
    }
    drop(reader);
    fs::remove_file(ppm).map_err(io)?;
    dng_styles::resize_camera(&data, w, h).map_err(invalid)
}

struct Preview {
    base: Vec<Rgb>,
    hdr: Vec<Rgb>,
    gain: GainMapTileEncodeRequest,
}

// Reduce in code space, then linearize the Display P3 samples. The gain
// codes remain untransferred. Avoid a full 50 MP floating-point allocation.
fn reduce(raster: &Raster8) -> Result<Vec<Rgb>> {
    raster.validate().map_err(invalid)?;
    let (w, h) = (raster.width as usize, raster.height as usize);
    let step = w.div_ceil(1024).max(h.div_ceil(768));
    let (rw, rh) = (w / step, h / step);
    let channels = raster.format.bytes_per_pixel();
    let mut reduced = Vec::with_capacity(rw * rh);
    for j in 0..rh {
        let (top, bottom) = (j * h / rh, (j + 1) * h / rh);
        for i in 0..rw {
            let (left, right) = (i * w / rw, (i + 1) * w / rw);
            let mut sum = [0u32; 3];
            for y in top..bottom {
                let row = &raster.data[y * raster.bytes_per_row..];
                for p in row[left * channels..right * channels].chunks_exact(channels) {
                    for (a, &b) in sum.iter_mut().zip(p) {
                        *a += u32::from(b)
                    }
                }
            }
            if channels == 1 {
                sum = [sum[0]; 3];
            }
            reduced.push(sum.map(|v| v as f32 / ((bottom - top) * (right - left) * 255) as f32));
        }
    }
    dng_styles::resize_camera(&reduced, rw, rh).map_err(invalid)
}

fn preview_guides(plan: &DngPlan<'_>) -> Result<Preview> {
    let decode = |data: &[u8], format| {
        ZuneJpegProvider::new()
            .decode_raster(&JpegRasterDecodeRequest {
                data: data.to_vec(),
                format,
            })
            .map_err(invalid)
    };
    let mut base = reduce(&decode(plan.primary, RasterPixelFormat::Rgb8)?)?;
    for sample in base.as_flattened_mut() {
        *sample = srgb_decode(sample.clamp(0., 1.));
    }
    // One ISO parameter set can describe three distinct JPEG components.
    let (format, profile) = crate::live_photo::gain_map_target(plan.gain)?;
    let gain = decode(plan.gain, format)?;
    if (gain.width, gain.height) != (plan.width / 2, plan.height / 2) {
        return Err(invalid(
            "decoded ISO Gain Map dimensions disagree with the DNG preview",
        ));
    }
    let m = &plan.metadata;
    let channel = IsoGainChannel {
        minimum_log2: m.gain_map_min[0],
        maximum_log2: m.gain_map_max[0],
        gamma: m.gamma[0],
        base_offset: m.offset_sdr[0],
        alternate_offset: m.offset_hdr[0],
    };
    let mut hdr = base.clone();
    for (pixel, code) in hdr.iter_mut().zip(reduce(&gain)?) {
        for (component, code) in pixel.iter_mut().zip(code) {
            *component = apply_iso_gain_sample((*component).into(), code.into(), &channel, 1.)
                .map_err(invalid)? as f32;
        }
    }
    let mut gain = GainMapTileEncodeRequest::reference_compatible(gain, profile);
    gain.quality = 98;
    Ok(Preview { base, hdr, gain })
}

fn attach_gain(
    primary: &[u8],
    plan: &DngPlan<'_>,
    request: GainMapTileEncodeRequest,
) -> Result<Vec<u8>> {
    let expected_channels = request.raster.format.bytes_per_pixel();
    let hdr = crate::live_photo::attach_jpeg_gain_map(
        &LibHeifProvider::new(),
        primary,
        plan.alternate_icc.as_deref(),
        &plan.metadata,
        request,
        Ok,
    )?;
    let gain = xdremux_heif::validate_gain_map_semantics(&hdr)
        .map_err(invalid)?
        .structure;
    if (gain.width, gain.height) != (plan.width / 2, plan.height / 2)
        || usize::from(gain.channel_count) != expected_channels
        || derived_tmap_payload(&hdr).map_err(invalid)?
            != plan.metadata.to_tmap_payload(true).map_err(invalid)?
    {
        return Err(invalid("source ISO Gain Map parameters changed"));
    }
    Ok(hdr)
}

fn learn(
    adapter: &AppleAdapterClient,
    pair: &LearnedPair,
    work: &Path,
) -> Result<(Vec<u8>, Vec<Rgb>)> {
    let key_path = work.join("key.f16");
    let expected = dng_styles::display_codes(&pair.residual_target);
    for (name, linear, codes) in [
        (
            "source",
            &pair.source,
            dng_styles::display_codes(&pair.source),
        ),
        ("target", &pair.target, expected.clone()),
    ] {
        let rgba: Vec<u8> = linear
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 1.])
            .flat_map(f32::to_le_bytes)
            .collect();
        fs::write(work.join(format!("{name}.f32")), rgba).map_err(io)?;
        let half = pack_linear_rgba_f16(codes.as_flattened()).map_err(invalid)?;
        fs::write(work.join(format!("{name}.f16")), half).map_err(io)?;
    }
    let facts = adapter.styles_primitive(&json!({
        "schema_version":2,"operation":"styles-learn","input_path":work,"output_path":key_path
    }))?;
    if facts["coefficient_bytes"] != APPLE_STYLE_BYTE_COUNT {
        return Err(invalid("unexpected native Learn coefficient layout"));
    }
    let key = dng_styles::regularize_key(&fs::read(&key_path).map_err(io)?).map_err(invalid)?;
    fs::write(key_path, &key).map_err(io)?;
    adapter.styles_primitive(&json!({
        "schema_version":2,"operation":"styles-delta","input_path":work,"output_path":work
    }))?;
    let delta = pixels(&work.join("delta.f32"), LEARN_WIDTH, LEARN_HEIGHT)?;
    let restored = pixels(&work.join("replay.f32"), LEARN_WIDTH, LEARN_HEIGHT)?;
    dng_styles::residual_codes(&delta, &restored, &expected).map_err(invalid)?;
    Ok((key, delta))
}

fn coded_matte(mask: AppleL8Mask, orientation: u8) -> Result<AppleL8Mask> {
    let raster = Raster8::new(
        mask.width,
        mask.height,
        mask.width as usize,
        RasterPixelFormat::Mono8,
        mask.pixels,
    )
    .map_err(invalid)?;
    let coded = raster
        .undo_irot(if orientation == 6 { 3 } else { 0 })
        .map_err(invalid)?;
    let mask = AppleL8Mask::new(coded.width, coded.height, coded.data).map_err(invalid)?;
    resize_semantic_matte(&mask, WIDTH as u32, HEIGHT as u32)
}

fn vision_masks(adapter: &AppleAdapterClient, preview: &Path, orientation: u8) -> Result<Mattes> {
    adapter
        .vision_semantic_mattes(
            preview,
            &APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES,
            Some(orientation.into()),
            None,
        )?
        .into_iter()
        .map(|(role, mask)| Ok((role, coded_matte(mask, orientation)?)))
        .collect()
}

fn encode_primary(
    adapter: &AppleAdapterClient,
    preview: &Path,
    work: &Path,
    masks: &Mattes,
    orientation: u8,
) -> Result<Vec<u8>> {
    let mut payloads = Vec::new();
    for role in APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES {
        let mask = masks
            .get(&role)
            .ok_or_else(|| invalid(format!("missing {role:?} matte")))?;
        let mut payload = if role == AppleSemanticRole::Person {
            build_apple_portrait_effects_matte_payload(mask.width, mask.height, mask.pixels.clone())
        } else {
            build_apple_semantic_matte_payload(role, mask.width, mask.height, mask.pixels.clone())
        }
        .map_err(invalid)?;
        payload.description.orientation = Some(orientation);
        payloads.push(payload);
    }
    let path = work.join("primary.heic");
    adapter.write_auxiliary(
        preview,
        &path,
        &payloads,
        apple_style_maker_apple_dictionary(),
        Some(0.98),
    )?;
    fs::read(path).map_err(io)
}

struct Resources<'a> {
    hdr: &'a [u8],
    linear: &'a EncodedHevcResource,
    delta: &'a EncodedHevcResource,
    key: &'a [u8],
    fit: &'a GuideFit,
    base: &'a [Rgb],
    masks: &'a Mattes,
}

impl Resources<'_> {
    fn metadata(&self, codes: &[Rgb]) -> Result<Vec<u8>> {
        let (curve, linear, mapped) = self.fit.tone_curve(codes, self.base).map_err(invalid)?;
        let tone: Vec<_> = self.base.iter().copied().map(luminance).collect();
        let statistics = guide_statistics(
            WIDTH,
            HEIGHT,
            self.base.as_flattened(),
            &tone,
            &linear,
            &mapped,
            self.masks,
        )?;
        // The guides are already in coded coordinates, including EXIF 6.
        let light_map = |luma: &[f32]| {
            apple_style_light_map(&AppleStyleLightMapRequest {
                width: WIDTH,
                height: HEIGHT,
                luma,
                storage_orientation: 1,
            })
            .map_err(invalid)
        };
        let person = self.masks.get(&AppleSemanticRole::Person);
        dng_styles::property_list(&AppleStylePropertyListRequest {
            style_data: self.key,
            global_tone_curve: &curve.data,
            baseline_exposure: self.fit.baseline.into(),
            scene_type: 0,
            statistics: &statistics,
            people_ratio: mask_mean(person).into(),
            person_masks_valid_hint: if person.is_some_and(|m| m.pixels.iter().any(|&x| x >= 128)) {
                1.
            } else {
                -1.
            },
            skin_ratio: mask_mean(self.masks.get(&AppleSemanticRole::Skin)).into(),
            tone_light_map: &light_map(&tone)?,
            linear_light_map: &light_map(&self.fit.linear_luma)?,
            base_gain: 1.,
            linear_gain: 4.,
            original_range_min: self.fit.range[0].into(),
            original_range_max: self.fit.range[1].into(),
            face_exposure_boost: 1.,
        })
        .map_err(invalid)
    }

    fn assemble(&self, metadata: &[u8]) -> Result<Vec<u8>> {
        assemble_photographic_styles_heif(
            self.hdr,
            &PhotographicStylesAssembly {
                style_property_list: metadata,
                style_delta_hvcc: &self.delta.hvcc,
                style_delta_tile_payload: &self.delta.payload,
                style_delta_tile_width: self.delta.width,
                style_delta_tile_height: self.delta.height,
                style_delta_grid_width: self.delta.width,
                style_delta_grid_height: self.delta.height,
                style_delta_rows: 1,
                style_delta_columns: 1,
                linear_thumbnail_hvcc: &self.linear.hvcc,
                linear_thumbnail_payload: &self.linear.payload,
                linear_thumbnail_width: self.linear.width,
                linear_thumbnail_height: self.linear.height,
            },
        )
        .map_err(invalid)
    }

    fn assemble_readback(&self, adapter: &AppleAdapterClient, work: &Path) -> Result<Vec<u8>> {
        // Materialize the encoder's actual auxiliary graph. The initial curve
        // never leaves staging. Its replacement is based on decoded Main10.
        let codes: Vec<Rgb> = self
            .fit
            .thumbnail
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| p.map(|v| f32::from(v) / 65535.))
            .collect();
        let initial = self.assemble(&self.metadata(&codes)?)?;
        let thumbnail = extract_style_reconstruction_resources(&initial)
            .map_err(invalid)?
            .linear_thumbnail_heif;
        drop(initial);
        let linear = work.join("linear.heic");
        fs::write(&linear, &thumbnail).map_err(io)?;
        let path = work.join("decoded.f32");
        let facts=adapter.styles_primitive(&json!({
            "schema_version":2,"operation":"styles-thumbnail-codes","input_path":linear,"output_path":path
        }))?;
        if facts["raster"]["width"] != WIDTH || facts["raster"]["height"] != HEIGHT {
            return Err(invalid("unexpected decoded Linear Thumbnail geometry"));
        }
        let metadata = self.metadata(&pixels(&path, WIDTH, HEIGHT)?)?;
        let output = self.assemble(&metadata)?;
        let final_resources = extract_style_reconstruction_resources(&output).map_err(invalid)?;
        if final_resources.metadata != metadata
            || LibHeifProvider::new()
                .extract_primary_hevc_resource(&final_resources.linear_thumbnail_heif)
                .map_err(invalid)?
                != *self.linear
            || LibHeifProvider::new()
                .extract_primary_hevc_resource(&final_resources.delta_map_heif)
                .map_err(invalid)?
                != *self.delta
            || primary_image_signature(&output).map_err(invalid)?
                != primary_image_signature(self.hdr).map_err(invalid)?
            || derived_tmap_payload(&output).map_err(invalid)?
                != derived_tmap_payload(self.hdr).map_err(invalid)?
            || extract_gain_map_hevc_resources(&output).map_err(invalid)?
                != extract_gain_map_hevc_resources(self.hdr).map_err(invalid)?
        {
            return Err(invalid(
                "Styles assembly changed a primary, HDR or editing resource",
            ));
        }
        adapter.semantic_style_properties_facts(&final_resources.metadata, self.key)?;
        fs::write(work.join("styles.plist"), final_resources.metadata).map_err(io)?;
        fs::write(work.join("delta.heic"), final_resources.delta_map_heif).map_err(io)?;
        fs::write(linear, final_resources.linear_thumbnail_heif).map_err(io)?;
        Ok(output)
    }
}

fn validate_file(
    adapter: &AppleAdapterClient,
    path: &Path,
    plan: &DngPlan<'_>,
    work: &Path,
    texture_validation: TextureValidationMode,
) -> Result<()> {
    let file = fs::read(path).map_err(io)?;
    let geometry = primary_coded_geometry(&file).map_err(invalid)?;
    let properties = adapter.imageio_image_properties(path)?;
    if (geometry.width, geometry.height) != (plan.width, plan.height)
        || geometry.mirror_axis.is_some()
        || geometry.quarter_turns_ccw != if plan.orientation == 6 { 3 } else { 0 }
        || properties.orientation.unwrap_or(1) != u32::from(plan.orientation)
        || xdremux_heif::primary_sdr_color_space(&file).map_err(invalid)?
            != xdremux_metadata::SdrColorSpace::DisplayP3
        || !adapter
            .imageio_gain_map_facts(path)?
            .has_geometry(plan.width / 2, plan.height / 2)
    {
        return Err(invalid(
            "published image geometry, Display P3 profile or ISO Gain Map mismatch",
        ));
    }
    let expected_maker_apple = apple_style_maker_apple_dictionary();
    validate_maker_apple_properties(
        &expected_maker_apple,
        &properties.maker_apple_integer_dictionaries,
    )?;
    let expected_tag84 = expected_maker_apple
        .get("84")
        .ok_or_else(|| invalid("canonical MakerApple tag 84 dictionary is missing"))?;
    let portable_facts =
        validate_portable_styles_and_texture_heif(&file, expected_tag84).map_err(invalid)?;
    if portable_facts.texture_aux_count < 12 {
        return Err(invalid(
            "missing generated Texture semantic auxiliary masks",
        ));
    }
    let (skin, person) = xdremux_heif::extract_style_display_mattes(&file).map_err(invalid)?;
    if skin.is_none() || person.is_none() {
        return Err(invalid("missing primary-linked skin or person matte"));
    }
    if let TextureValidationMode::VerifyNativeReadback { expected_people } = texture_validation {
        let readback_dir = work.join("texture-portable-readback");
        fs::create_dir(&readback_dir).map_err(io)?;
        let readback = adapter.texture_readback_existing(TextureExistingReadbackRequest {
            input: path,
            contents: &file,
            directory: &readback_dir,
        })?;
        if readback.people().len() != expected_people {
            return Err(invalid(format!(
                "native Texture readback person count {} disagrees with generated {}",
                readback.people().len(),
                expected_people,
            )));
        }
        let plist_people = readback
            .people()
            .iter()
            .map(TexturePerson::property_list_value)
            .collect::<Result<Vec<_>>>()?;
        apple_texture_property_list(&plist_people).map_err(invalid)?;
    }
    let native = adapter.styles_primitive(&json!({
        "schema_version":2,"operation":"styles-decode-reverse","input_path":path,
        "output_path":work,"supported_metadata_versions":[15],"max_edge":WIDTH
    }))?;
    let scale = WIDTH as f64 / f64::from(plan.width);
    let expected_width = (f64::from(plan.width) * scale).floor() as usize;
    let expected_height = (f64::from(plan.height) * scale).floor() as usize;
    if native["metadata_version"] != 15
        || native["orientation"] != plan.orientation
        || native["coefficient_bytes"] != APPLE_STYLE_BYTE_COUNT
        || native["coefficient_float16"] != true
        || native["thumbnail"]["width"] != WIDTH
        || native["thumbnail"]["height"] != HEIGHT
        || ["unstyled", "original_hdr"].iter().any(|&name| {
            native[name]["width"] != expected_width || native[name]["height"] != expected_height
        })
    {
        return Err(invalid(
            "native Styles reverse readback disagrees with the final HEIC",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_readback_and_a_competing_writer_leave_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("photo.heic");
        assert!(publish(b"complete", &out, dir.path(), |_| Err(invalid("rejected"))).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let result = publish(b"complete", &out, dir.path(), |staged| {
            assert_eq!(fs::read(staged).unwrap(), b"complete");
            assert!(!out.exists());
            fs::write(&out, b"other").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&out).unwrap(), b"other");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let next = dir.path().join("next.heic");
        publish(b"validated", &next, dir.path(), |_| Ok(())).unwrap();
        assert_eq!(fs::read(next).unwrap(), b"validated");
    }

    #[test]
    fn portrait_mattes_are_rotated_back_to_coded_order_exactly_once() {
        let mask = AppleL8Mask::new(2, 3, vec![1, 2, 3, 4, 5, 6]).unwrap();
        let coded = coded_matte(mask.clone(), 6).unwrap();
        let corners = |m: &AppleL8Mask| {
            [
                m.pixels[0],
                m.pixels[WIDTH - 1],
                m.pixels[WIDTH * (HEIGHT - 1)],
                m.pixels[WIDTH * HEIGHT - 1],
            ]
        };
        assert_eq!((coded.width, coded.height), (720, 540));
        assert_eq!(corners(&coded), [2, 6, 1, 5]);
        assert_eq!(corners(&coded_matte(mask, 1).unwrap()), [1, 2, 5, 6]);
    }
}
