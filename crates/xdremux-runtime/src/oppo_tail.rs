use xdremux_container::{
    complete_oppo_camera_tail, is_oppo_private_hdr_tail_entry, pack_filtered_oppo_camera_tail,
    ExtractedLhdr,
};
use xdremux_engine::OutputIntent;

use crate::{Result, RuntimeError};

pub(crate) fn build_tail(
    source: &[u8],
    extracted: &ExtractedLhdr,
    output: OutputIntent,
) -> Result<Vec<u8>> {
    match output {
        OutputIntent::Standard => {
            let mut preserve = |entry: &xdremux_container::ManifestEntry| {
                !is_oppo_private_hdr_tail_entry(&entry.name)
            };
            pack_filtered_oppo_camera_tail(
                source,
                &extracted.manifest_info,
                extracted.data_base,
                &mut preserve,
            )
            .map_err(|error| RuntimeError::external("OPPO camera tail", error))
        }
        OutputIntent::OppoGallery => complete_oppo_camera_tail(source, &extracted.manifest_info)
            .map_err(|error| RuntimeError::external("OPPO camera tail", error)),
    }
}
