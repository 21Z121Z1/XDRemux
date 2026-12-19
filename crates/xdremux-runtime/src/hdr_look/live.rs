use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::json;
use xdremux_engine::HdrLookMode;
use xdremux_format::f16;
use xdremux_hdr::de_ltm::video::{
    decode_live_thumbnail, register_video_luma, GlobalMotion, LiveCurveSequence, LiveFrameCurves,
    LiveKeyframe, NativeLookAnchor,
};
use xdremux_hdr::de_ltm::{positive_luminance, sample_bilinear, AreaReduction};
use xdremux_hdr::LinearPixel;
use xdremux_motion_photo::{live_hdr_primary, replace_live_hdr_primary, LiveHdrPrimary};

use super::{failure, io, route_a::ThumbnailEncoding, HdrLookVideoReceipt};
use crate::{apple_adapter::AppleAdapterClient, Result, RuntimeError};

type Size = (usize, usize);
type Luma = Vec<[f32; 1]>;

#[derive(Clone, Copy, Deserialize)]
struct Time {
    value: i64,
    scale: u32,
}

impl Time {
    fn ticks(self, scale: u32) -> Result<i64> {
        let value = i128::from(self.value) * i128::from(scale);
        let denominator = i128::from(self.scale);
        if denominator == 0 || value % denominator != 0 {
            return Err(failure(
                "native frame timestamp is not integral in source ticks",
            ));
        }
        i64::try_from(value / denominator).map_err(|_| failure("native timestamp overflow"))
    }

    fn seconds(self) -> Result<f64> {
        if self.scale == 0 {
            return Err(failure("native timestamp has zero timescale"));
        }
        Ok(self.value as f64 / f64::from(self.scale))
    }
}

#[derive(Deserialize)]
struct Frame {
    pts: Time,
    key4: f64,
    h: f64,
}

#[derive(Deserialize)]
struct Thumbnail {
    pts: Time,
    width: usize,
    height: usize,
}

#[derive(Deserialize)]
struct Collection {
    track_id: u32,
    width: usize,
    height: usize,
    frames: Vec<Frame>,
    end: Time,
    still_time: Time,
    thumbnails: Vec<Thumbnail>,
    bypassed: bool,
    reversed: bool,
    clean: [f64; 4],
}

#[derive(Deserialize)]
struct StillObservation {
    thumbnail: Geometry,
    linear_thumbnail_encoding: ThumbnailEncoding,
}

#[derive(Deserialize)]
struct Geometry {
    width: usize,
    height: usize,
}

fn math<T>(value: xdremux_hdr::Result<T>) -> Result<T> {
    value.map_err(|error| RuntimeError::external("Live Photo HDR math", error))
}

fn observe<T: serde::de::DeserializeOwned>(
    client: &AppleAdapterClient,
    request: serde_json::Value,
) -> Result<T> {
    serde_json::from_value(client.styles_primitive(&request)?)
        .map_err(|e| RuntimeError::external("Live Photo native observations", e))
}

fn read_pixels<const N: usize>(
    path: &Path,
    size: Size,
    decode: impl Fn([u8; N]) -> f32,
) -> Result<Vec<LinearPixel>> {
    let data = fs::read(path).map_err(io)?;
    let count = size
        .0
        .checked_mul(size.1)
        .filter(|&n| n > 0)
        .ok_or_else(|| failure("invalid native video raster size"))?;
    if count.checked_mul(4 * N) != Some(data.len()) {
        return Err(failure(format!(
            "incomplete decoded video raster {}",
            path.display()
        )));
    }
    data.chunks_exact(4 * N)
        .map(|pixel| {
            let pixel = std::array::from_fn(|channel| {
                decode(pixel[channel * N..(channel + 1) * N].try_into().unwrap())
            });
            if pixel.iter().all(|x| x.is_finite()) {
                Ok(pixel)
            } else {
                Err(failure("non-finite decoded video sample"))
            }
        })
        .collect()
}

fn half_pixels(path: &Path, size: Size) -> Result<Vec<LinearPixel>> {
    read_pixels(path, size, |bits| f16::from_le_bytes(bits).to_f32())
}

fn float_pixels(path: &Path, size: Size) -> Result<Vec<LinearPixel>> {
    read_pixels(path, size, f32::from_le_bytes)
}

fn reduce_luma(pixels: &[LinearPixel], source: Size, target: Size) -> Result<Luma> {
    let mut reducer = math(AreaReduction::<1>::new(source, target))?;
    let mut row = vec![[0.]; source.0];
    for pixels in pixels.chunks_exact(source.0) {
        for (out, pixel) in row.iter_mut().zip(pixels) {
            *out = [positive_luminance(pixel)];
        }
        math(reducer.push_row(&row))?;
    }
    math(reducer.finish())
}

fn fit_size(size: Size) -> Size {
    if size.0 >= size.1 {
        (size.0.min(192), (size.1 * size.0.min(192) / size.0).max(32))
    } else {
        ((size.0 * size.1.min(192) / size.1).max(32), size.1.min(192))
    }
}

fn frame_path(dir: &Path, role: &str, index: usize) -> std::path::PathBuf {
    dir.join(format!("{role}-{index}.f16"))
}

fn scalar_at(values: &[[f32; 1]], size: Size, x: f64, y: f64) -> f32 {
    sample_bilinear(
        values,
        size,
        x * size.0 as f64 - 0.5,
        y * size.1 as f64 - 0.5,
    )[0]
}

fn center(index: usize, size: Size) -> (f64, f64) {
    (
        ((index % size.0) as f64 + 0.5) / size.0 as f64,
        ((index / size.0) as f64 + 0.5) / size.1 as f64,
    )
}

fn photo_observation(
    client: &AppleAdapterClient,
    photo: &Path,
    dir: &Path,
    require_scene: bool,
) -> Result<Option<StillObservation>> {
    if !dir.join("linear.heic").exists() {
        let bytes = fs::read(photo).map_err(io)?;
        let resources = match xdremux_heif::extract_style_reconstruction_resources(&bytes) {
            Ok(resources) => resources,
            Err(_) if !require_scene => return Ok(None),
            Err(e) => {
                return Err(RuntimeError::external(
                    "long Live Photo gap requires the still LinearThumbnail",
                    e,
                ))
            }
        };
        fs::write(dir.join("styles.plist"), resources.metadata).map_err(io)?;
        fs::write(dir.join("linear.heic"), resources.linear_thumbnail_heif).map_err(io)?;
    }
    observe(
        client,
        json!({
            "schema_version":2, "operation":"styles-decode-linear-thumbnail", "output_path":dir
        }),
    )
    .map(Some)
}

struct StillAlignment {
    transform: GlobalMotion,
    correlation: f64,
    /// The still's published SDR luminance. Co-located with `hdr` so a pair
    /// yields the still's own gain at that object point.
    sdr: Luma,
    hdr: Luma,
    hdr_size: Size,
    headroom: f32,
}

fn align_still(
    client: &AppleAdapterClient,
    dir: &Path,
    video_y: &[[f32; 1]],
    motion_size: Size,
    read_size: Size,
) -> Result<StillAlignment> {
    let response = client.styles_primitive(&json!({
        "schema_version":2, "operation":"styles-readback",
        "input_path":dir.join("hdr.heic"), "output_path":dir, "width":read_size.0, "height":read_size.1
    }))?;
    let headroom = response["hdr_content_headroom"]
        .as_f64()
        .filter(|v| *v > 1.)
        .ok_or_else(|| failure("the paired still does not expose native HDR headroom"))?
        as f32;
    let read = |role: &str| -> Result<Vec<LinearPixel>> {
        let path = dir.join(role);
        let values = float_pixels(&path, read_size)?;
        fs::remove_file(path).map_err(io)?;
        Ok(values)
    };
    let published_sdr = read("published_sdr.f32")?;
    let still_y = reduce_luma(&published_sdr, read_size, motion_size)?;
    let sdr = published_sdr
        .iter()
        .map(|pixel| [positive_luminance(pixel)])
        .collect::<Luma>();
    drop(published_sdr);
    let hdr = read("published_hdr.f32")?
        .iter()
        .map(|pixel| [positive_luminance(pixel)])
        .collect::<Luma>();
    let fit = math(register_video_luma(&still_y, video_y, motion_size))?;
    Ok(StillAlignment {
        transform: fit.transform,
        correlation: fit.correlation,
        sdr,
        hdr,
        hdr_size: read_size,
        headroom,
    })
}

fn check_collection(
    collection: &Collection,
    primary: &LiveHdrPrimary,
    mode: HdrLookMode,
) -> Result<()> {
    if collection.track_id != primary.track_id
        || collection.width != usize::from(primary.width)
        || collection.height != usize::from(primary.height)
        || collection.frames.len() != primary.presentation_ticks.len()
        || collection.end.ticks(primary.movie_timescale)?
            != i64::try_from(primary.movie_duration)
                .map_err(|_| failure("source movie duration exceeds native timestamps"))?
        || collection.reversed != (mode == HdrLookMode::DeLtm && !collection.bypassed)
    {
        return Err(failure(
            "native decoder disagrees with source primary track geometry, timing or style state",
        ));
    }
    for (frame, tick) in collection.frames.iter().zip(&primary.presentation_ticks) {
        if frame.pts.ticks(primary.media_timescale)? != *tick
            || !frame.key4.is_finite()
            || frame.key4 <= 0.
            || !frame.h.is_finite()
            || frame.h <= 0.
        {
            return Err(failure(
                "invalid exact primary PTS or smartstyle-info exposure",
            ));
        }
    }
    Ok(())
}

fn native_anchor(
    frame: &LiveFrameCurves<'_>,
    source: &[LinearPixel],
    size: Size,
    clean: [f64; 4],
    still: &StillAlignment,
) -> Result<NativeLookAnchor> {
    if still.correlation < 0.5 {
        return Err(failure(format!(
            "cannot register the native HDR still to video (correlation {:.3})",
            still.correlation
        )));
    }
    let [x0, y0, w, h] = clean;
    let (fw, fh) = (size.0 as f64, size.1 as f64);
    // Use co-located coded-canvas pixels inside the clean aperture. Each pair
    // is the video's physical scene luminance at a pixel and the gain the
    // still applies at the same object point. A sparse thumbnail would miss
    // narrow speculars; a global SDR highlight gate would confuse a sunlit
    // diffuse surface with one.
    let observations = source.iter().enumerate().filter_map(|(i, sdr)| {
        let luma = positive_luminance(sdr);
        if luma < 0.25 {
            return None;
        }
        let (x, y) = center(i, size);
        if x * fw < x0 + 8. || x * fw >= x0 + w - 8. || y * fh < y0 + 8. || y * fh >= y0 + h - 8. {
            return None;
        }
        let (sx, sy) = still.transform.apply(x, y);
        if !(0. ..=1.).contains(&sx) || !(0. ..=1.).contains(&sy) {
            return None;
        }
        let still_sdr = scalar_at(&still.sdr, still.hdr_size, sx, sy);
        if still_sdr < 0.05 {
            return None;
        }
        let peak = sdr[0].max(sdr[1]).max(sdr[2]);
        let scene_y = frame.scene_y(luma, peak, x, y);
        // The still never darkens a diffuse surface; a ratio below one is
        // registration residue and would fit a negative gain.
        let still_gain = (scalar_at(&still.hdr, still.hdr_size, sx, sy) / still_sdr).max(1.0);
        Some((scene_y, still_gain))
    });
    math(NativeLookAnchor::fit(observations, still.headroom))
}

fn render_frame(
    path: &Path,
    frame: &LiveFrameCurves<'_>,
    styled: &[LinearPixel],
    color: &[LinearPixel],
    size: Size,
    calibration: Option<&NativeLookAnchor>,
) -> Result<()> {
    let mut output = vec![0u8; color.len() * 8];
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let stripe = size.1.div_ceil(workers) * size.0;
    std::thread::scope(|scope| {
        for (part, buffer) in output.chunks_mut(stripe * 8).enumerate() {
            let start = part * stripe;
            scope.spawn(move || {
                for (i, pixel) in buffer.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    let index = start + i;
                    let (x, y) = center(index, size);
                    let hdr = frame.render(&color[index], &styled[index], x, y, calibration);
                    for (channel, bytes) in hdr.into_iter().zip(pixel.as_chunks_mut::<2>().0) {
                        bytes.copy_from_slice(&f16::from_f32(channel).to_le_bytes());
                    }
                }
            });
        }
    });
    fs::write(path, output).map_err(io)
}

pub(super) fn render(
    photo: &Path,
    dir: &Path,
    mode: HdrLookMode,
    adapter: &Path,
) -> Result<HdrLookVideoReceipt> {
    let movie = dir.join("original.mov");
    // Route A leaves these in the still's private staging directory. Release
    // them before creating the video decoder's scratch.
    if mode == HdrLookMode::DeLtm {
        for role in ["original_sdr.f32", "unstyled.f32", "original_hdr.f32"] {
            match fs::remove_file(dir.join(role)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(e)),
            }
        }
    }
    let bytes = fs::read(&movie).map_err(io)?;
    let primary = live_hdr_primary(&bytes)
        .map_err(|e| RuntimeError::external("source Live Photo primary", e))?;
    let size = (usize::from(primary.width), usize::from(primary.height));
    let client = AppleAdapterClient::new(adapter);
    let video = tempfile::Builder::new()
        .prefix("video-")
        .tempdir_in(dir)
        .map_err(io)?;
    let collection: Collection = observe(
        &client,
        json!({
            "schema_version":2, "operation":"live-styles-decode", "input_path":movie,
            "output_path":video.path(), "unstyled": mode == HdrLookMode::DeLtm
        }),
    )?;
    check_collection(&collection, &primary, mode)?;
    let still_time = collection.still_time.seconds()?;
    let times = collection
        .frames
        .iter()
        .map(|f| f.pts.seconds())
        .collect::<Result<Vec<_>>>()?;
    let nearest = times
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - still_time).abs().total_cmp(&(*b - still_time).abs()))
        .unwrap()
        .0;
    let mut exact = Vec::new();
    let thumb_size = collection
        .thumbnails
        .first()
        .map(|t| (t.width, t.height))
        .ok_or_else(|| failure("missing video LinearThumbnail observations"))?;
    for thumbnail in &collection.thumbnails {
        if (thumbnail.width, thumbnail.height) != thumb_size {
            return Err(failure(
                "video LinearThumbnail geometry changes within the clip",
            ));
        }
        let tick = thumbnail.pts.ticks(primary.media_timescale)?;
        let index = primary
            .presentation_ticks
            .binary_search(&tick)
            .map_err(|_| failure("video LinearThumbnail has no exact primary frame PTS"))?;
        if exact.last().is_some_and(|&previous| previous >= index) {
            return Err(failure("duplicate or unordered video LinearThumbnail PTS"));
        }
        exact.push(index);
    }
    let mut spans = exact
        .windows(2)
        .map(|key| times[key[1]] - times[key[0]])
        .collect::<Vec<_>>();
    spans.sort_unstable_by(f64::total_cmp);
    let median = *spans
        .get(spans.len() / 2)
        .ok_or_else(|| failure("too few exact video LinearThumbnails"))?;
    let gap_limit = (2.5 * median).max(0.14);
    let still_gap = exact.windows(2).find_map(|pair| {
        let a = times[pair[0]];
        let b = times[pair[1]];
        (a < still_time && still_time < b && b - a > gap_limit).then_some(b - a)
    });
    let still = photo_observation(&client, photo, dir, still_gap.is_some())?;
    let still_key4 = still.as_ref().map(|o| o.linear_thumbnail_encoding.exposure);
    let analysis_size = fit_size(size);
    let color_role = if collection.reversed {
        "unstyled"
    } else {
        "sdr"
    };
    let mut origin = vec![GlobalMotion::IDENTITY];
    let mut previous: Option<Luma> = None;
    let mut worst_motion = 1.0_f64;
    let mut keys = Vec::new();
    let mut still_alignment = None;
    let mut still_base = None;
    let mut thumb_index = 0;
    for (index, frame) in collection.frames.iter().enumerate() {
        let color = half_pixels(&frame_path(video.path(), color_role, index), size)?;
        let guide = reduce_luma(&color, size, analysis_size)?;
        if let Some(previous) = &previous {
            let estimate = math(register_video_luma(previous, &guide, analysis_size))?;
            worst_motion = worst_motion.min(estimate.correlation);
            origin.push(estimate.transform.then(*origin.last().unwrap()));
        }
        if exact.get(thumb_index) == Some(&index) {
            let path = video.path().join(format!("thumbnail-{thumb_index}.f32"));
            let codes = float_pixels(&path, thumb_size)?;
            fs::remove_file(path).map_err(io)?;
            let scene = math(decode_live_thumbnail(
                &codes,
                still_key4.unwrap_or(frame.key4),
                frame.h,
            ))?;
            let base = reduce_luma(&color, size, thumb_size)?;
            keys.push(math(LiveKeyframe::fit(
                index,
                times[index],
                &base,
                scene,
                thumb_size,
            ))?);
            thumb_index += 1;
        }
        if index == nearest && (still_gap.is_some() || mode == HdrLookMode::PreserveGainMap) {
            let styled_guide = if collection.reversed {
                let styled = half_pixels(&frame_path(video.path(), "sdr", index), size)?;
                reduce_luma(&styled, size, analysis_size)?
            } else {
                guide.clone()
            };
            let read_size = if mode == HdrLookMode::PreserveGainMap {
                size
            } else {
                analysis_size
            };
            let alignment = align_still(&client, dir, &styled_guide, analysis_size, read_size)?;
            still_alignment = Some(alignment);
            if still_gap.is_some() {
                still_base = Some(reduce_luma(&color, size, thumb_size)?);
            }
        }
        previous = Some(guide);
    }
    if let Some(base) = still_base {
        let alignment = still_alignment.as_ref().unwrap();
        if alignment.correlation < 0.85 {
            return Err(failure(format!("cannot register the still LinearThumbnail across the video gap (correlation {:.3})", alignment.correlation)));
        }
        let still =
            still.ok_or_else(|| failure("missing the still LinearThumbnail for the video gap"))?;
        let still_size = (still.thumbnail.width, still.thumbnail.height);
        let path = dir.join("thumbnail_codes.f32");
        let scene = math(
            still
                .linear_thumbnail_encoding
                .decode(&float_pixels(&path, still_size)?),
        )?
        .iter()
        .map(|p| [positive_luminance(p)])
        .collect::<Luma>();
        fs::remove_file(path).map_err(io)?;
        let scene = (0..thumb_size.0 * thumb_size.1)
            .map(|index| {
                let (x, y) = center(index, thumb_size);
                let (sx, sy) = alignment.transform.apply(x, y);
                if (0. ..=1.).contains(&sx) && (0. ..=1.).contains(&sy) {
                    [scalar_at(&scene, still_size, sx, sy)]
                } else {
                    [0.]
                }
            })
            .collect();
        let position = keys.partition_point(|key| key.pts_seconds < still_time);
        keys.insert(
            position,
            math(LiveKeyframe::fit(
                nearest, still_time, &base, scene, thumb_size,
            ))?,
        );
    }
    let sequence = math(LiveCurveSequence::new(keys, origin, thumb_size))?;
    let calibration = if mode == HdrLookMode::PreserveGainMap {
        let sdr = half_pixels(&frame_path(video.path(), "sdr", nearest), size)?;
        Some(native_anchor(
            &math(sequence.frame(nearest, times[nearest]))?,
            &sdr,
            size,
            collection.clean,
            still_alignment.as_ref().unwrap(),
        )?)
    } else {
        None
    };
    for (index, &time) in times.iter().enumerate() {
        let curves = math(sequence.frame(index, time))?;
        let sdr_path = frame_path(video.path(), "sdr", index);
        let sdr = half_pixels(&sdr_path, size)?;
        let color_path = frame_path(video.path(), color_role, index);
        let neutral = if collection.reversed {
            Some(half_pixels(&color_path, size)?)
        } else {
            None
        };
        render_frame(
            &frame_path(video.path(), "hdr", index),
            &curves,
            &sdr,
            neutral.as_deref().unwrap_or(&sdr),
            size,
            calibration.as_ref(),
        )?;
        fs::remove_file(sdr_path).map_err(io)?;
        if collection.reversed {
            fs::remove_file(color_path).map_err(io)?;
        }
    }
    // 2.2x the source rate: B-frame reordering plus a higher target keeps the
    // HLG re-encode's readback error under a quarter stop at p99, which the
    // 1.25x target could not reach on detail-heavy clips.
    let target_bps = (primary.bits_per_second.saturating_mul(11).saturating_add(2) / 5)
        .clamp(28_000_000, 60_000_000);
    let manifest = video.path().join("encode.json");
    fs::write(&manifest, json!({
        "width": primary.width, "height":primary.height, "media_timescale":primary.media_timescale,
        "movie_timescale":primary.movie_timescale, "presentation_ticks":primary.presentation_ticks,
        "movie_duration":primary.movie_duration, "target_bps":target_bps
    }).to_string()).map_err(io)?;
    let donor = video.path().join("encoded.mov");
    client.styles_primitive(&json!({
        "schema_version":2, "operation":"live-hlg-encode", "input_path":manifest, "output_path":donor
    }))?;
    let donor = fs::read(donor).map_err(io)?;
    let output = replace_live_hdr_primary(&bytes, &donor)
        .map_err(|e| RuntimeError::external("Live Photo primary track replacement", e))?;
    let result =
        live_hdr_primary(&output).map_err(|e| RuntimeError::external("Live Photo final MOV", e))?;
    fs::write(dir.join("hdr.mov"), output).map_err(io)?;
    // Destroy the raw decoder and encoder staging before handing the pair to publication.
    video.close().map_err(io)?;
    Ok(HdrLookVideoReceipt {
        width: primary.width,
        height: primary.height,
        frames: times.len(),
        thumbnail_keyframes: exact.len(),
        still_anchor_frame: nearest,
        still_board_inserted: still_gap.is_some(),
        still_gap_seconds: still_gap,
        minimum_motion_correlation: worst_motion,
        still_registration_correlation: still_alignment.map(|a| a.correlation),
        native_reversal: collection.reversed,
        style_bypassed: collection.bypassed,
        source_bps: primary.bits_per_second,
        target_bps,
        encoded_bps: result.bits_per_second,
    })
}
