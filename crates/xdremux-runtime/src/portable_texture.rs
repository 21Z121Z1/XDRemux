//! Cross-platform clean-room Texture Styles generator and HEIF assembler.
//!
//! Computes all 3 Texture effect statistic groups (`Mattify`,
//! `UnderEyeBrightening`, `SkinSmoothingStandalone`) purely on CPU from the
//! upright extended-linear Display P3 analysis image, constructs the 13
//! semantic masks + matched per-person instance masks, encodes each L8 mask
//! losslessly via `libheif`, and assembles the version-3 Texture HEIF graph
//! (including MakerApple tag 25 `0x0020_2000`).

use std::collections::BTreeMap;

use xdremux_codec::{LibHeifProvider, Raster8, RasterPixelFormat};
use xdremux_engine::{
    apple_texture_property_list, build_texture_person_plist_value, compute_texture_person_stats,
    derive_clean_room_teeth_mask_l8, match_faces_to_person_instances,
    rasterize_normalized_hulls_l8, AppleL8Mask, TextureFaceObservation, TextureMaskSet,
    TextureNormalizedPoint,
};
use xdremux_hdr::SceneLinearRgb;
use xdremux_heif::{assemble_portable_texture_styles_heif, PortableTextureStyleMask};

use crate::infer_client::PortableStylesObservations;
use crate::portable_portrait::resize_l8_bilinear;
use crate::{Result, RuntimeError};

const HAIR_AUX_URI: &str = "urn:com:apple:photo:2019:aux:semantichairmatte";
const PERSON_INSTANCE_AUX_URI: &str = "tag:apple.com,2026:photo:aux:semanticpersoninstances";

struct EncodedTextureMask {
    auxiliary_type: String,
    matte_heif: Vec<u8>,
    instance_reference_key: Option<String>,
}

/// Generate clean-room Texture Styles metadata and auxiliary masks on top of
/// an already-assembled HDR Photographic Styles HEIC.
///
/// Returns `(assembled_heic_bytes, matched_person_count)`.
pub(crate) fn generate_and_assemble(
    heif: &LibHeifProvider,
    styles_heif: &[u8],
    analysis_sdr_linear_p3: &SceneLinearRgb,
    obs: &PortableStylesObservations,
) -> Result<(Vec<u8>, usize)> {
    const CONTEXT: &str = "portable Texture Styles";
    let w = analysis_sdr_linear_p3.width;
    let h = analysis_sdr_linear_p3.height;
    let w_u32 =
        u32::try_from(w).map_err(|_| RuntimeError::new(CONTEXT, "analysis width exceeds u32"))?;
    let h_u32 =
        u32::try_from(h).map_err(|_| RuntimeError::new(CONTEXT, "analysis height exceeds u32"))?;
    let plane_len = w
        .checked_mul(h)
        .ok_or_else(|| RuntimeError::new(CONTEXT, "analysis pixel count overflows"))?;
    if plane_len == 0 || analysis_sdr_linear_p3.samples.len() != plane_len * 3 {
        return Err(RuntimeError::new(
            CONTEXT,
            "invalid Display P3 linear analysis raster",
        ));
    }

    let resized_or_zero = |key: &str| -> Result<Vec<u8>> {
        if let Some(mask) = obs.masks.get(key) {
            Ok(resize_l8_bilinear(mask, w_u32, h_u32)?.pixels)
        } else {
            Ok(vec![0_u8; plane_len])
        }
    };

    let skin = resized_or_zero("skin")?;
    let hair = resized_or_zero("hair")?;
    let person = resized_or_zero("person")?;
    let glasses = resized_or_zero("glasses")?;

    // Face-skin mask: prefer dedicated face-skin observation intersected with
    // detected face bounds, falling back to general skin intersected with face
    // bounds when no dedicated face-skin channel is present.
    let raw_faceskin = if let Some(fs) = obs.masks.get("faceskin") {
        let resized = resize_l8_bilinear(fs, w_u32, h_u32)?.pixels;
        if resized.iter().any(|&v| v > 0) {
            resized
        } else {
            skin.clone()
        }
    } else {
        skin.clone()
    };
    let face_skin = intersect_mask_with_faces(&raw_faceskin, w, h, &obs.faces);
    let non_face_skin: Vec<u8> = skin
        .iter()
        .zip(&face_skin)
        .map(|(&s, &f)| s.saturating_sub(f))
        .collect();

    // Landmark convex-hull protection masks (nose 46..=58, outer lips 26..=39,
    // left eyebrow 14..=19 + right eyebrow 20..=25).
    let nose_groups: Vec<&[TextureNormalizedPoint]> =
        obs.faces.iter().map(|f| &f.landmarks_76[46..=58]).collect();
    let lips_groups: Vec<&[TextureNormalizedPoint]> =
        obs.faces.iter().map(|f| &f.landmarks_76[26..=39]).collect();
    let eyebrow_groups: Vec<&[TextureNormalizedPoint]> = obs
        .faces
        .iter()
        .flat_map(|f| [&f.landmarks_76[14..=19], &f.landmarks_76[20..=25]])
        .collect();

    let nose = rasterize_normalized_hulls_l8(&nose_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;
    let lips = rasterize_normalized_hulls_l8(&lips_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;
    let eyebrows = rasterize_normalized_hulls_l8(&eyebrow_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    // Teeth mask: use SAM / explicit teeth observation when present and non-empty,
    // otherwise use the clean-room inner-lip whiteness/low-chroma detector.
    let teeth = match obs.masks.get("teeth") {
        Some(mask) if mask.pixels.iter().any(|&v| v > 0) => {
            resize_l8_bilinear(mask, w_u32, h_u32)?.pixels
        }
        _ => derive_clean_room_teeth_mask_l8(&analysis_sdr_linear_p3.samples, w, h, &obs.faces)
            .map_err(|msg| RuntimeError::new(CONTEXT, msg))?,
    };

    // Hands mask from optional hand observations (honest empty when none detected).
    let hand_groups: Vec<&[TextureNormalizedPoint]> = obs.hands.iter().map(Vec::as_slice).collect();
    let hands = rasterize_normalized_hulls_l8(&hand_groups, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    // Optional ears & tattoo regions stay explicitly empty (honest zero masks).
    let ears = vec![0_u8; plane_len];
    let tattoos = vec![0_u8; plane_len];

    // Prepare per-person instance masks resized to analysis resolution.
    let mut resized_instances: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, inst_mask) in &obs.person_instances {
        let pixels = resize_l8_bilinear(inst_mask, w_u32, h_u32)?.pixels;
        if pixels.iter().any(|&v| v > 0) {
            resized_instances.push((name.clone(), pixels));
        }
    }
    if resized_instances.is_empty() && !obs.faces.is_empty() && person.iter().any(|&v| v > 0) {
        resized_instances.push(("person_instance_0".to_owned(), person.clone()));
    }

    let instance_slices: Vec<&[u8]> = resized_instances
        .iter()
        .map(|(_, pixels)| pixels.as_slice())
        .collect();
    let face_rois: Vec<xdremux_engine::TextureNormalizedRect> =
        obs.faces.iter().map(|f| f.face_roi).collect();
    let matches = match_faces_to_person_instances(&face_rois, &instance_slices, w, h)
        .map_err(|msg| RuntimeError::new(CONTEXT, msg))?;

    let mut plist_people = Vec::with_capacity(matches.len());
    let mut matched_instance_masks: Vec<(String, Vec<u8>)> = Vec::with_capacity(matches.len());

    for (idx, matched) in matches.iter().enumerate() {
        let face = &obs.faces[matched.face_index];
        let inst_pixels = &resized_instances[matched.instance_index].1;
        let mask_set = TextureMaskSet {
            width: w,
            height: h,
            face_skin: &face_skin,
            skin: &skin,
            person_instance: inst_pixels,
            hair: &hair,
            nose: &nose,
            lips: &lips,
            glasses: &glasses,
            ears: &ears,
            tattoos: &tattoos,
        };
        let stats = compute_texture_person_stats(&analysis_sdr_linear_p3.samples, &mask_set, face)
            .map_err(|msg| RuntimeError::new("portable Texture statistics", msg))?;
        let face_id = (idx + 1) as u64;
        let reference_key = format!("DerivedPortableInstance{}", idx + 1);
        plist_people.push(build_texture_person_plist_value(
            face_id,
            &reference_key,
            face,
            &stats,
            w_u32,
            h_u32,
        ));
        matched_instance_masks.push((reference_key, inst_pixels.clone()));
    }

    let texture_plist = apple_texture_property_list(&plist_people)
        .map_err(|error| RuntimeError::external("portable Texture plist", error))?;

    // Encode all 13 canonical Texture semantic masks + N matched person instances.
    let semantic_entries: BTreeMap<&str, &[u8]> = BTreeMap::from([
        (
            "tag:apple.com,2026:photo:aux:semanticskinmattev2",
            skin.as_slice(),
        ),
        (HAIR_AUX_URI, hair.as_slice()),
        (
            "tag:apple.com,2026:photo:aux:semanticteethmattev2",
            teeth.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticglassesmattev2",
            glasses.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticpersonmatte",
            person.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticfaceskinmatte",
            face_skin.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticnonfaceskinmatte",
            non_face_skin.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticnosematte",
            nose.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticlipsmatte",
            lips.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticeyebrowsmatte",
            eyebrows.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semantichandsmatte",
            hands.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semanticearsmatte",
            ears.as_slice(),
        ),
        (
            "tag:apple.com,2026:photo:aux:semantictattoomatte",
            tattoos.as_slice(),
        ),
    ]);

    let mut encoded_masks =
        Vec::with_capacity(semantic_entries.len() + matched_instance_masks.len());
    for (uri, pixels) in semantic_entries {
        let raster = Raster8::new(w_u32, h_u32, w, RasterPixelFormat::Mono8, pixels.to_vec())
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let matte_heif = heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        encoded_masks.push(EncodedTextureMask {
            auxiliary_type: uri.to_owned(),
            matte_heif,
            instance_reference_key: None,
        });
    }
    for (reference_key, pixels) in matched_instance_masks {
        let raster = Raster8::new(w_u32, h_u32, w, RasterPixelFormat::Mono8, pixels)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        let matte_heif = heif
            .encode_lossless_matte_heif(&raster)
            .map_err(|error| RuntimeError::external(CONTEXT, error))?;
        encoded_masks.push(EncodedTextureMask {
            auxiliary_type: PERSON_INSTANCE_AUX_URI.to_owned(),
            matte_heif,
            instance_reference_key: Some(reference_key),
        });
    }

    let mask_refs: Vec<PortableTextureStyleMask<'_>> = encoded_masks
        .iter()
        .map(|entry| PortableTextureStyleMask {
            auxiliary_type: &entry.auxiliary_type,
            matte_heif: &entry.matte_heif,
            instance_reference_key: entry.instance_reference_key.as_deref(),
        })
        .collect();

    let assembled = assemble_portable_texture_styles_heif(styles_heif, &texture_plist, &mask_refs)
        .map_err(|error| RuntimeError::external("portable Texture HEIF assembly", error))?;

    Ok((assembled, plist_people.len()))
}

fn intersect_mask_with_faces(
    mask: &[u8],
    width: usize,
    height: usize,
    faces: &[TextureFaceObservation],
) -> Vec<u8> {
    if faces.is_empty() {
        return vec![0_u8; width * height];
    }
    let mut out = vec![0_u8; width * height];
    for face in faces {
        let roi = face.face_roi.clamped_unit();
        let x0 = (roi.x * width as f64).floor().clamp(0.0, width as f64) as usize;
        let x1 = ((roi.x + roi.width) * width as f64)
            .ceil()
            .clamp(0.0, width as f64) as usize;
        let y0 = (roi.y * height as f64).floor().clamp(0.0, height as f64) as usize;
        let y1 = ((roi.y + roi.height) * height as f64)
            .ceil()
            .clamp(0.0, height as f64) as usize;
        for y in y0..y1 {
            let row = y * width;
            for x in x0..x1 {
                out[row + x] = out[row + x].max(mask[row + x]);
            }
        }
    }
    out
}

#[allow(dead_code)]
fn _ensure_mask_type(_: &AppleL8Mask) {}
