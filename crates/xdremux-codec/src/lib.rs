#![forbid(unsafe_code)]

mod error;
mod model;
pub mod portable;

pub use error::{CodecError, Result};
pub use model::{
    orient_heif_l8, orient_heif_rgb8, orient_heif_rgb_f32, undo_heif_l8, undo_heif_rgb16,
    EncodedGainMapTiles, EncodedHevcResource, EncodedHevcTile, GainMapTileEncodeRequest,
    HeifRasterDecodeRequest, JpegRasterDecodeRequest, NormalizedRaster, PrimaryHeifEncodeRequest,
    Raster8, RasterPixelFormat,
};
pub use portable::{LibHeifProvider, ZuneJpegProvider};
