//! Prepare intermediate Live Photo Styles observations. No publication until
//! the thumbnail encoder and paired still have independent consumer coverage.
use crate::{Result, RuntimeError};
use xdremux_engine::{apple_live_frame_style, apple_live_texture_metadata, AppleLiveFrameStyle};
use xdremux_motion_photo::{live_hlg_timeline, LiveHlgTimeline};

const CONTEXT: &str = "portable Live Photo guides";

pub struct PortableLiveStyleGuides {
    pub timing: LiveHlgTimeline,
    pub frames: Vec<AppleLiveFrameStyle>,
    pub neutral_texture: Vec<u8>,
}

/// Input is tightly packed full-range RGB48LE, decoded from limited-range
/// BT.2020 HLG in coded order. The decoder supplies presentation ticks in the
/// source media clock. Reject a shifted, missing or duplicated observation.
pub fn prepare_portable_live_styles(
    movie: &[u8],
    pts: &[u64],
    width: u16,
    height: u16,
    rgb48: &[u8],
) -> Result<PortableLiveStyleGuides> {
    let timing = live_hlg_timeline(movie).map_err(|e| RuntimeError::external(CONTEXT, e))?;
    if ![width, height]
        .iter()
        .all(|d| (2..=128).contains(d) && d.is_multiple_of(2))
        || pts != &timing.boundaries[..timing.boundaries.len() - 1]
    {
        return Err(RuntimeError::new(
            CONTEXT,
            "mismatched observation geometry or presentation ticks",
        ));
    }
    let stride = usize::from(width) * usize::from(height) * 6;
    if rgb48.len() != stride * pts.len() {
        return Err(RuntimeError::new(CONTEXT, "unexpected RGB48 byte count"));
    }
    let decode = |word: &[u8; 2]| {
        // Reference white for this scene proxy is HLG signal 0.5.
        let code = f64::from(u16::from_le_bytes(*word)) / 65535.;
        xdremux_hdr::decode_hlg(code)
            .map(|v| (12. * v) as f32)
            .map_err(|e| RuntimeError::external(CONTEXT, e))
    };
    let peak = rgb48
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .max_by_key(|p| u16::from_le_bytes(*p))
        .ok_or_else(|| RuntimeError::new(CONTEXT, "empty clip"))?;
    let exposure = decode(&peak)?.max(1.);
    let mut frames = Vec::with_capacity(pts.len());
    for frame in rgb48.chunks_exact(stride) {
        let linear = frame
            .as_chunks::<2>()
            .0
            .iter()
            .map(decode)
            .collect::<Result<Vec<_>>>()?;
        frames.push(
            apple_live_frame_style(&linear, exposure)
                .map_err(|e| RuntimeError::external(CONTEXT, e))?,
        );
    }
    let neutral_texture =
        apple_live_texture_metadata().map_err(|e| RuntimeError::external(CONTEXT, e))?;
    Ok(PortableLiveStyleGuides {
        timing,
        frames,
        neutral_texture,
    })
}
