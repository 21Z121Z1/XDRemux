//! The convert entry point must report the HDR metadata it preserved and the
//! published file must declare exactly those carriers.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xdremux_codec::{GainMapTileEncodeRequest, LibHeifProvider};
use xdremux_engine::{
    GainMapChannels, GainMapCodecLayout, GainMapEncodeProfile, GainMapTileEncoder,
};
use xdremux_format::ChromaSampling;
use xdremux_heif::{
    assemble_iso_gain_map_heif, DirectHevcGainMap, GainMapTile, HdrGainMapProfile,
    HdrMetadataAssembly, IsoGainMapAssembly,
};
use xdremux_metadata::{HdrStaticMetadata, HdrTransfer};

#[path = "../../test_support/metadata_vectors.rs"]
mod metadata_vectors;
use metadata_vectors::{
    content_light, decode_hex, expected_registered, gain_map_raster, mastering, APPLE_TMAP_HEX,
    HDRGM_XMP,
};

const JXRS_MARKER: &[u8] = b"\0jxrs";

#[path = "../../test_support/fixture_bytes.rs"]
mod fixture_bytes;
use fixture_bytes::fixture;

fn unique_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time must be after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xdremux-cli-hdr-metadata-{}-{stamp}",
        std::process::id()
    ))
}

fn path_arg(path: &Path) -> OsString {
    path.as_os_str().to_owned()
}

#[path = "../../test_support/synthetic_jpeg.rs"]
mod synthetic_jpeg;
use synthetic_jpeg::tiny_rgb_jpeg;

/// Build a ProXDR-layout source whose derived HDR image declares fixed
/// metadata carriers.
fn metadata_bearing_source() -> Vec<u8> {
    let fixture_bytes = fixture("proxdr/oppo/find-x9-ultra/uhdr-master-v1-01.heic");
    let boundary = xdremux_container::extract(&fixture_bytes)
        .unwrap()
        .manifest_info
        .extension_start;
    let base = &fixture_bytes[..boundary];
    let encoded = LibHeifProvider::new()
        .encode_gain_map_tiles(&GainMapTileEncodeRequest::reference_compatible(
            gain_map_raster(8, 7),
            GainMapEncodeProfile {
                width: 8,
                height: 7,
                channels: GainMapChannels::Rgb,
                layout: GainMapCodecLayout {
                    chroma: ChromaSampling::Yuv444,
                    luma_bit_depth: 8,
                    chroma_bit_depth: 8,
                },
            },
        ))
        .unwrap();
    let tiles = encoded
        .tiles
        .iter()
        .map(|tile| GainMapTile {
            payload: &tile.payload,
            width: tile.width,
            height: tile.height,
        })
        .collect::<Vec<_>>();
    let static_metadata = HdrStaticMetadata {
        mastering_display: Some(mastering()),
        content_light_level: Some(content_light()),
    };
    let registered = expected_registered();
    let mut body = assemble_iso_gain_map_heif(
        base,
        &IsoGainMapAssembly {
            gain_map: DirectHevcGainMap {
                gain_map_width: encoded.gain_map_width,
                gain_map_height: encoded.gain_map_height,
                tile_width: encoded.tile_width,
                tile_height: encoded.tile_height,
                tiles: &tiles,
                hvcc: &encoded.hvcc,
                profile: xdremux_heif::GainMapEncodeProfile {
                    channels: xdremux_heif::GainMapChannels::Rgb,
                    chroma: ChromaSampling::Yuv444,
                    luma_bit_depth: 8,
                    chroma_bit_depth: 8,
                },
            },
            tmap_payload: &decode_hex(APPLE_TMAP_HEX),
            xmp_payload: HDRGM_XMP,
            alternate_icc: None,
            profile: Some(HdrGainMapProfile {
                transfer: HdrTransfer::Pq,
            }),
            hdr_metadata: Some(HdrMetadataAssembly {
                static_metadata: &static_metadata,
                registered_metadata: Some(&registered),
            }),
        },
    )
    .unwrap();

    let info = [
        1.0_f32, 1.0, 1.0, 1.0, 4.926, 4.926, 4.926, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 4.926, 4.926, 0.0,
    ];
    let info_start = body.len();
    for value in info {
        body.extend_from_slice(&value.to_le_bytes());
    }
    // 8x7 matches the fixture primary's coded 8:7 aspect.
    let jpeg = tiny_rgb_jpeg(8, 7);
    let data_start = body.len();
    body.extend_from_slice(&jpeg);
    let json_start = body.len();
    let manifest = format!(
        "[{{\"name\":\"local.uhdr.gainmap.info\",\"offset\":{},\"length\":80}},{{\"name\":\"local.uhdr.gainmap.data\",\"offset\":{},\"length\":{}}}]",
        json_start - info_start,
        json_start - data_start,
        jpeg.len()
    );
    body.extend_from_slice(manifest.as_bytes());
    body.extend_from_slice(JXRS_MARKER);
    let footer = u32::try_from(manifest.len() + JXRS_MARKER.len() + 4).unwrap();
    body.extend_from_slice(&footer.to_le_bytes());
    body
}

#[test]
fn convert_reports_preserved_hdr_metadata_and_publishes_it() {
    let work = unique_dir();
    fs::create_dir_all(&work).expect("temporary test directory must be created");
    let input = work.join("source.heic");
    let output = work.join("output.heic");
    fs::write(&input, metadata_bearing_source()).unwrap();

    let args = vec![
        OsString::from("convert"),
        OsString::from("--input"),
        path_arg(&input),
        OsString::from("--output"),
        path_arg(&output),
        OsString::from("--hdr-profile"),
        OsString::from("bt2020-pq"),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = xdremux_cli::run_from(args, &mut stdout, &mut stderr);
    assert_eq!(
        code,
        0,
        "CLI conversion failed: {}",
        String::from_utf8_lossy(&stderr)
    );
    let stdout = String::from_utf8(stdout).expect("CLI stdout must be UTF-8");
    assert!(stdout.contains("converted:"), "{stdout}");
    assert!(
        stdout.contains(
            "HDR metadata preserved from source: mastering display, content light level, dynamic metadata"
        ),
        "{stdout}"
    );

    let converted = fs::read(&output).expect("CLI must publish the output file");
    let observed = xdremux_heif::extract_hdr_metadata(&converted)
        .expect("published HDR metadata must be readable");
    assert_eq!(
        observed.static_metadata.mastering_display,
        Some(mastering())
    );
    assert_eq!(
        observed.static_metadata.content_light_level,
        Some(content_light())
    );
    assert!(observed.has_dynamic_metadata());
    let mut json = Vec::new();
    let code = xdremux_cli::run_from(
        [
            OsString::from("validate"),
            output.as_os_str().to_owned(),
            OsString::from("--semantic"),
            OsString::from("--json"),
        ],
        &mut json,
        &mut stderr,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
    let report: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let registered = &report["details"]["value"]["semantics"]["registered_metadata"];
    assert_eq!(registered["dynamic_metadata"], "syntax-checked");
    assert_eq!(registered["display_adaptation"], "not-applied");
    assert_eq!(registered["base_mapping"], "not-present");
    fs::remove_dir_all(work).ok();
}
