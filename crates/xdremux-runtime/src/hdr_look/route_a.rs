use std::fs::{self, File};
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use serde::Deserialize;
use serde_json::json;
use xdremux_codec::{GainMapTileEncodeRequest, LibHeifProvider, Raster8, RasterPixelFormat};
use xdremux_engine::{
    GainMapCodecLayout, GainMapTileEncoder, STYLE_RECONSTRUCTION_METADATA_VERSIONS,
};
use xdremux_format::ChromaSampling;
use xdremux_hdr::de_ltm::{
    camera_guided_luminance, decode_deltm_thumbnail, encode_route_a_gains, eval_luma_grid_y,
    fit_monotone_local_grid_weighted, p3_to_oklab, positive_luminance,
    recover_clipped_highlight_core, register_thumbnail, render_deltm_color, sample_bilinear,
    thumbnail_fit_weights, AreaReduction, Bt2100Shoulder, RouteAGainMap,
    STILL_CLIPPED_CORE_THRESHOLD, STILL_OOTF_GAMMA,
};
use xdremux_hdr::{fitted_even_dimensions, LinearPixel, LinearThumbnailEncoding};
use xdremux_heif::{
    assemble_iso_gain_map_heif, extract_style_reconstruction_resources, primary_coded_geometry,
    primary_image_signature, validate_deltm_linear_thumbnail, validate_gain_map_semantics,
    DirectHevcGainMap, GainMapChannels, GainMapTile, IsoGainMapAssembly,
};
use xdremux_metadata::{make_apple_tmap_payload_with_channel_count, make_hdrgm_xmp};

use super::{failure, io};
use crate::apple_adapter::AppleAdapterClient;
use crate::{Result, RuntimeError};

#[derive(Deserialize)]
struct NativeObservations {
    unstyled: Geometry,
    sdr: Geometry,
    thumbnail: Geometry,
    source_hdr: SourceHdrObservation,
    linear_thumbnail_encoding: ThumbnailEncoding,
}

#[derive(Deserialize)]
struct SourceHdrObservation {
    content_headroom: f64,
    raster: Option<Geometry>,
}

#[derive(Deserialize)]
struct Geometry {
    width: usize,
    height: usize,
}

impl Geometry {
    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

#[derive(Deserialize)]
pub(super) struct ThumbnailEncoding {
    #[serde(rename = "Gain")]
    gain: f32,
    #[serde(rename = "OriginalRangeMin")]
    minimum: f32,
    #[serde(rename = "OriginalRangeMax")]
    maximum: f32,
    #[serde(rename = "4")]
    pub(super) exposure: f64,
    h: f64,
}

impl ThumbnailEncoding {
    pub(super) fn decode(&self, codes: &[LinearPixel]) -> xdremux_hdr::Result<Vec<LinearPixel>> {
        decode_deltm_thumbnail(
            codes,
            LinearThumbnailEncoding {
                gain: self.gain,
                minimum: self.minimum,
                maximum: self.maximum,
            },
            self.exposure,
            self.h,
        )
    }
}

fn math<T>(result: xdremux_hdr::Result<T>) -> Result<T> {
    result.map_err(|e| RuntimeError::external("Route A HDR math", e))
}

pub(super) fn render(input: &Path, dir: &Path, max_edge: u32, adapter: &Path) -> Result<()> {
    let source = fs::read(input).map_err(io)?;
    let primary = primary_coded_geometry(&source)
        .map_err(|e| RuntimeError::external("Route A coded primary", e))?;
    let resources = extract_style_reconstruction_resources(&source).map_err(|e| {
        RuntimeError::external(
            "Route A requires Styles metadata, StyleDeltaMap and LinearThumbnail",
            e,
        )
    })?;

    let stored_thumb = validate_deltm_linear_thumbnail(&resources.linear_thumbnail_heif, primary)
        .map_err(|e| RuntimeError::external("Route A LinearThumbnail", e))?;

    // The adapter observes the same bytes used for assembly even if the
    // input pathname is concurrently replaced.
    let snapshot = dir.join("source.heic");
    fs::write(&snapshot, &source).map_err(io)?;
    fs::write(dir.join("styles.plist"), resources.metadata).map_err(io)?;
    fs::write(dir.join("linear.heic"), resources.linear_thumbnail_heif).map_err(io)?;
    fs::write(dir.join("delta.heic"), resources.delta_map_heif).map_err(io)?;
    let client = AppleAdapterClient::new(adapter);
    let response = client.styles_primitive(&json!({
        "schema_version": 2,
        "operation": "styles-decode-deltm",
        "input_path": snapshot,
        "output_path": dir,
        "supported_metadata_versions": STYLE_RECONSTRUCTION_METADATA_VERSIONS
    }))?;
    let observations: NativeObservations = serde_json::from_value(response)
        .map_err(|e| RuntimeError::external("Route A Apple observations", e))?;
    let size = (primary.width as usize, primary.height as usize);
    if observations.unstyled.size() != size || observations.sdr.size() != size {
        return Err(failure(
            "native SDR and unstyled rasters must match the full coded primary",
        ));
    }
    let thumb_size = observations.thumbnail.size();
    if thumb_size != (stored_thumb.width as usize, stored_thumb.height as usize) {
        return Err(failure(
            "decoded LinearThumbnail dimensions disagree with the coded thumbnail",
        ));
    }

    let (w, h) = size;
    let mut sdr = Rows::open(&dir.join("original_sdr.f32"), size)?;
    let mut unstyled = Rows::open(&dir.join("unstyled.f32"), size)?;
    let mut source_hdr = if observations.source_hdr.content_headroom > 1. {
        let raster = observations
            .source_hdr
            .raster
            .ok_or_else(|| failure("missing native source HDR raster"))?;
        if raster.size() != size {
            return Err(failure(
                "native source HDR raster must match the full coded primary",
            ));
        }
        Some(Rows::open(&dir.join("original_hdr.f32"), size)?)
    } else {
        None
    };
    let mut analysis = math(AreaReduction::<4>::new(size, thumb_size))?;
    let mut guide = source_hdr
        .is_some()
        .then(|| math(AreaReduction::<1>::new(size, thumb_size)))
        .transpose()?;
    let mut guide_row = vec![[0.]; w];
    for _ in 0..h {
        let u = unstyled.read()?;
        math(analysis.push_row(u))?;
        if let (Some(source_hdr), Some(guide)) = (&mut source_hdr, &mut guide) {
            let s = sdr.read()?;
            let hdr = source_hdr.read()?;
            for (x, [y]) in guide_row.iter_mut().enumerate() {
                *y = camera_guided_luminance(&u[x], &s[x], &hdr[x]);
            }
            math(guide.push_row(&guide_row))?;
        }
    }
    let base = math(analysis.finish())?;

    let thumb = {
        let mut rows = Rows::open(&dir.join("thumbnail_codes.f32"), thumb_size)?;
        let mut codes = Vec::with_capacity(thumb_size.0 * thumb_size.1);
        for _ in 0..thumb_size.1 {
            codes.extend_from_slice(rows.read()?);
        }
        let m = observations.linear_thumbnail_encoding;
        let thumbnail = math(m.decode(&codes))?;
        Thumb {
            pixels: thumbnail,
            ceiling: m.maximum * (m.exposure * m.h) as f32,
        }
    };

    let base_y: Vec<_> = base.iter().map(positive_luminance).collect();
    let thumb_y: Vec<_> = thumb.pixels.iter().map(positive_luminance).collect();
    let (dx, dy) = math(register_thumbnail(&base_y, &thumb_y, thumb_size))?;
    let aligned: Vec<_> = (0..thumb.pixels.len())
        .map(|i| {
            let (x, y) = ((i % thumb_size.0) as f64, (i / thumb_size.0) as f64);
            sample_bilinear(&thumb.pixels, thumb_size, x + dx, y + dy)
        })
        .collect();
    let target_y: Vec<_> = aligned.iter().map(positive_luminance).collect();
    let weights = math(thumbnail_fit_weights(&target_y, thumb_size))?;
    let log_y = |y: f32| y.max(1e-5).log2();
    let input_ev: Vec<_> = if let Some(guide) = guide {
        math(guide.finish())?
            .into_iter()
            .map(|[y]| log_y(y))
            .collect()
    } else {
        base_y.iter().copied().map(log_y).collect()
    };
    let board = math(fit_monotone_local_grid_weighted(
        &input_ev,
        &target_y.iter().copied().map(log_y).collect::<Vec<_>>(),
        &weights,
        thumb_size,
    ))?;
    let clip_detail = thumb.clipped_detail(&base, &aligned);
    let shoulder = math(Bt2100Shoulder::new(STILL_OOTF_GAMMA))?;
    let threshold = STILL_CLIPPED_CORE_THRESHOLD;
    let default_edge = (w.max(h) / 2) as u32;
    let edge = if max_edge == 0 {
        default_edge
    } else {
        max_edge.min(default_edge)
    };
    let gain_size = math(fitted_even_dimensions(w, h, edge & !1))?;
    let mut reduce = math(AreaReduction::<6>::new(size, gain_size))?;
    let (gain_w, gain_h) = gain_size;
    let mut base_peaks = vec![[0.0_f32; 3]; gain_w * gain_h];
    let gain_columns: Vec<_> = (0..w).map(|x| x * gain_w / w).collect();

    unstyled.rewind()?;
    if let Some(source_hdr) = &mut source_hdr {
        sdr.rewind()?;
        source_hdr.rewind()?;
    }
    let mut row = vec![[0.; 6]; w];
    for y in 0..h {
        let fy = (y as f64 + 0.5) / h as f64;
        let s = sdr.read()?;
        let u = unstyled.read()?;
        let hdr = source_hdr.as_mut().map(Rows::read).transpose()?;
        let gain_row_start = (y * gain_h / h) * gain_w;
        let peak_row = &mut base_peaks[gain_row_start..gain_row_start + gain_w];
        for (x, dst) in row.iter_mut().enumerate() {
            for (channel, value) in peak_row[gain_columns[x]].iter_mut().zip(s[x]) {
                *channel = channel.max(value);
            }
            let fx = (x as f64 + 0.5) / w as f64;
            let max = s[x][0].max(s[x][1]).max(s[x][2]);
            let curve_input = match hdr {
                Some(hdr) => camera_guided_luminance(&u[x], &s[x], &hdr[x]),
                None => positive_luminance(&u[x]),
            };
            let mut scene = eval_luma_grid_y(&board, curve_input, fx, fy);
            let chroma = if max > threshold {
                let sx = fx * thumb_size.0 as f64 - 0.5 + dx;
                let sy = fy * thumb_size.1 as f64 - 0.5 + dy;
                let [y, a, b, trust] = sample_bilinear(&clip_detail, thumb_size, sx, sy);
                scene = recover_clipped_highlight_core(scene, y, max, threshold);
                Some([a, b, trust])
            } else {
                None
            };
            let target = render_deltm_color(
                [u[x][0], u[x][1], u[x][2]],
                shoulder.map_luminance(scene),
                max,
                threshold,
                chroma,
            );
            *dst = [s[x][0], s[x][1], s[x][2], target[0], target[1], target[2]];
        }
        math(reduce.push_row(&row))?;
    }
    let map = math(encode_route_a_gains(
        &math(reduce.finish())?,
        &base_peaks,
        gain_size,
    ))?;
    let output = dir.join("hdr.heic");
    fs::write(&output, assemble(&source, map)?).map_err(io)?;
    let native = client.imageio_gain_map_facts(&output)?;
    let dimensions = (native.width as usize, native.height as usize);
    if dimensions != gain_size && dimensions != (gain_size.1, gain_size.0) {
        return Err(failure(format!(
            "ImageIO Gain Map geometry {dimensions:?} differs from encoded {gain_size:?}"
        )));
    }
    Ok(())
}

struct Thumb {
    pixels: Vec<LinearPixel>,
    ceiling: f32,
}

fn max_channel(pixel: &LinearPixel) -> f32 {
    pixel[0].max(pixel[1]).max(pixel[2])
}

impl Thumb {
    fn clipped_detail(&self, base: &[LinearPixel], aligned: &[LinearPixel]) -> Vec<[f32; 4]> {
        // Align the thumbnail's two color ratios using unclipped native
        // observations. The resulting chroma is only used in clipped cores.
        let mut red = Vec::new();
        let mut blue = Vec::new();
        let mut chroma = Vec::new();
        for (u, t) in base.iter().zip(aligned).step_by(4) {
            let [r, g, b, _] = *u;
            let [l, a, z] = p3_to_oklab([r, g, b]);
            chroma.push(a.hypot(z) / l.max(1e-4));
            if [r, g, b].into_iter().all(|v| (0.05..0.85).contains(&v))
                && t[..3].iter().all(|&v| v > 1e-4)
                && max_channel(t) < 0.85 * self.ceiling
            {
                red.push(((r / g) / (t[0] / t[1])).log2());
                blue.push(((b / g) / (t[2] / t[1])).log2());
            }
        }
        let median_gain = |v: &mut Vec<f32>| {
            let mid = v.len() / 2;
            if v.is_empty() {
                1.
            } else {
                v.select_nth_unstable_by(mid, f32::total_cmp)
                    .1
                    .exp2()
                    .clamp(0.5, 2.)
            }
        };
        let (r, b) = (median_gain(&mut red), median_gain(&mut blue));
        let p95 = chroma.len() * 95 / 100;
        let p95 = *chroma.select_nth_unstable_by(p95, f32::total_cmp).1;
        let t = ((p95 - 0.015) / 0.025).clamp(0., 1.);
        let color_confidence = t * t * (3. - 2. * t);
        self.pixels
            .iter()
            .map(|pixel| {
                let [l, a, z] = p3_to_oklab([r * pixel[0], pixel[1], b * pixel[2]]);
                let confidence = if max_channel(pixel) < 0.94 * self.ceiling {
                    color_confidence
                } else {
                    0.
                };
                [
                    positive_luminance(pixel),
                    a / l.max(1e-4),
                    z / l.max(1e-4),
                    confidence,
                ]
            })
            .collect()
    }
}

struct Rows {
    file: BufReader<File>,
    bytes: Vec<u8>,
    pixels: Vec<LinearPixel>,
}

impl Rows {
    fn open(path: &Path, (w, h): (usize, usize)) -> Result<Self> {
        let file = File::open(path).map_err(io)?;
        let len = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(16))
            .ok_or_else(|| failure("native RGBA byte length overflows"))?;
        if file.metadata().map_err(io)?.len() != len as u64 || w == 0 || h == 0 {
            return Err(failure(format!(
                "incomplete native RGBA raster {}",
                path.display()
            )));
        }
        Ok(Self {
            file: BufReader::new(file),
            bytes: vec![0; w * 16],
            pixels: vec![[0.; 4]; w],
        })
    }

    fn read(&mut self) -> Result<&[LinearPixel]> {
        self.file.read_exact(&mut self.bytes).map_err(io)?;
        for (dst, bytes) in self.pixels.iter_mut().zip(self.bytes.as_chunks::<16>().0) {
            for (c, data) in dst.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *c = f32::from_le_bytes(*data);
                if !c.is_finite() {
                    return Err(failure("Apple adapter returned a non-finite RGBA sample"));
                }
            }
        }
        Ok(&self.pixels)
    }

    fn rewind(&mut self) -> Result<()> {
        self.file.rewind().map_err(io)
    }
}

fn assemble(source: &[u8], map: RouteAGainMap) -> Result<Vec<u8>> {
    let (w, h) = (map.raster.width as u32, map.raster.height as u32);
    let raster = Raster8::new(
        w,
        h,
        map.raster.bytes_per_row,
        RasterPixelFormat::Rgb8,
        map.raster.data,
    )
    .map_err(|e| RuntimeError::external("Route A RGB Gain Map raster", e))?;
    let codec = LibHeifProvider::new();
    let mut request = GainMapTileEncodeRequest {
        raster,
        target: xdremux_engine::GainMapEncodeProfile {
            width: w,
            height: h,
            channels: xdremux_engine::GainMapChannels::Rgb,
            layout: GainMapCodecLayout {
                chroma: ChromaSampling::Yuv444,
                luma_bit_depth: 8,
                chroma_bit_depth: 8,
            },
        },
        tile_size: 1024,
        quality: 52,
    };
    let mut info = [0.; 20];
    info[..3].copy_from_slice(&map.min_ev.map(f64::exp2));
    info[4..7].copy_from_slice(&map.max_ev.map(f64::exp2));
    info[7..10].copy_from_slice(&map.gamma);
    info[10..16].fill(map.offset);
    info[16] = 1.;
    info[17] = map.capacity_ev.exp2();
    let tmap = make_apple_tmap_payload_with_channel_count(&info, true, 3)
        .map_err(|e| RuntimeError::external("Route A ISO metadata", e))?;
    let xmp = make_hdrgm_xmp(&info).map_err(|e| RuntimeError::external("Route A hdrgm XMP", e))?;
    // Preserve RGB detail when the carrier fits the reference size range.
    // Retry the carrier only, with the same rendered pixels and metadata.
    let budget = source.len().saturating_add(680_000);
    let mut output = Vec::new();
    for (chroma, quality) in [
        (ChromaSampling::Yuv444, 74),
        (ChromaSampling::Yuv444, 70),
        (ChromaSampling::Yuv444, 52),
        (ChromaSampling::Yuv444, 46),
        (ChromaSampling::Yuv420, 46),
        (ChromaSampling::Yuv420, 40),
    ] {
        if quality >= 70 && w.saturating_mul(h) > 4_000_000 {
            continue;
        }
        request.target.layout.chroma = chroma;
        request.quality = quality;
        let encoded = codec
            .encode_gain_map_tiles(&request)
            .map_err(|e| RuntimeError::external("Route A Gain Map HEVC encode", e))?;
        let tiles: Vec<_> = encoded
            .tiles
            .iter()
            .map(|t| GainMapTile {
                payload: &t.payload,
                width: t.width,
                height: t.height,
            })
            .collect();
        output = assemble_iso_gain_map_heif(
            source,
            &IsoGainMapAssembly {
                gain_map: DirectHevcGainMap {
                    gain_map_width: w,
                    gain_map_height: h,
                    tile_width: encoded.tile_width,
                    tile_height: encoded.tile_height,
                    tiles: &tiles,
                    hvcc: &encoded.hvcc,
                    profile: xdremux_heif::GainMapEncodeProfile {
                        channels: GainMapChannels::Rgb,
                        chroma: request.target.layout.chroma,
                        luma_bit_depth: 8,
                        chroma_bit_depth: 8,
                    },
                },
                tmap_payload: &tmap,
                xmp_payload: &xmp,
                alternate_icc: None,
                profile: None,
                hdr_metadata: None,
            },
        )
        .map_err(|e| RuntimeError::external("Route A HEIF assembly", e))?;
        if output.len() <= budget {
            break;
        }
    }
    validate_gain_map_semantics(&output)
        .map_err(|e| RuntimeError::external("Route A HEIF validation", e))?;
    let signature = |bytes: &[u8]| {
        primary_image_signature(bytes)
            .map_err(|e| RuntimeError::external("Route A compressed SDR identity", e))
    };
    if signature(source)? != signature(&output)? {
        return Err(failure("Route A changed the source compressed SDR primary"));
    }
    Ok(output)
}
