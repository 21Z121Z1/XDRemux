//! Source-declared HDR metadata must survive a real conversion and be read back
//! from the published bytes. The source used here is a public HEIF fixture
//! whose canonical graph is authored once with fixed metadata carriers, then
//! given the vendor extension layout the ProXDR analyzer expects. The metadata
//! values are fixed inputs; no test value is derived from the reader under test.
use std::fs;

use xdremux_codec::{GainMapTileEncodeRequest, LibHeifProvider};
use xdremux_engine::{
    ConversionRequest, GainMapChannels, GainMapCodecLayout, GainMapEncodeProfile,
    GainMapTileEncoder, HdrExportProfile, HdrMetadataOrigin,
};
use xdremux_format::ChromaSampling;
use xdremux_heif::{
    assemble_iso_gain_map_heif, DirectHevcGainMap, GainMapTile, HdrGainMapProfile,
    HdrMetadataAssembly, IsoGainMapAssembly,
};
use xdremux_metadata::{HdrStaticMetadata, HdrTransfer};
use xdremux_runtime::PortableRuntime;

#[path = "../../test_support/metadata_vectors.rs"]
mod metadata_vectors;
use metadata_vectors::{
    content_light, expected_registered, gain_map_raster, mastering, APPLE_TMAP_HEX, HDRGM_XMP,
};

const JXRS_MARKER: &[u8] = b"\0jxrs";

#[path = "../../test_support/fixture_bytes.rs"]
mod fixture_bytes;
use fixture_bytes::fixture;

fn decode_hex(value: &str) -> Vec<u8> {
    assert_eq!(value.len() % 2, 0);
    metadata_vectors::decode_hex(value)
}

#[path = "../../test_support/synthetic_jpeg.rs"]
mod synthetic_jpeg;
use synthetic_jpeg::tiny_rgb_jpeg;

/// Author a canonical dual-layer graph carrying fixed HDR metadata carriers.
fn canonical_body_with_metadata(base: &[u8]) -> Vec<u8> {
    let encoded = LibHeifProvider::new()
        .encode_gain_map_tiles(&GainMapTileEncodeRequest::reference_compatible(
            gain_map_raster(16, 12),
            GainMapEncodeProfile {
                width: 16,
                height: 12,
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
    assemble_iso_gain_map_heif(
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
    .unwrap()
}

/// Wrap a HEIF body in the vendor extension layout the ProXDR analyzer reads.
fn with_vendor_extension(mut body: Vec<u8>) -> Vec<u8> {
    let info = [
        1.0_f32, 1.0, 1.0, 1.0, 4.926, 4.926, 4.926, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 4.926, 4.926, 0.0,
    ];
    let info_start = body.len();
    for value in info {
        body.extend_from_slice(&value.to_le_bytes());
    }
    let jpeg = tiny_rgb_jpeg(16, 12);
    let data_start = body.len();
    body.extend_from_slice(&jpeg);
    let json_start = body.len();
    let info_offset = json_start - info_start;
    let data_offset = json_start - data_start;
    let manifest = format!(
        "[{{\"name\":\"local.uhdr.gainmap.info\",\"offset\":{info_offset},\"length\":80}},{{\"name\":\"local.uhdr.gainmap.data\",\"offset\":{data_offset},\"length\":{}}}]",
        jpeg.len()
    );
    body.extend_from_slice(manifest.as_bytes());
    body.extend_from_slice(JXRS_MARKER);
    let footer_length = u32::try_from(manifest.len() + JXRS_MARKER.len() + 4).unwrap();
    body.extend_from_slice(&footer_length.to_le_bytes());
    body
}

fn metadata_bearing_source() -> Vec<u8> {
    let base = fixture("motion-photo/samsung/heif-ultrahdr-01.heic");
    with_vendor_extension(canonical_body_with_metadata(&base))
}

fn it35_item_count(bytes: &[u8]) -> usize {
    use xdremux_format::isobmff::{parse_meta_box, scan_top_level_boxes, META};
    use xdremux_format::FourCC;
    let top = scan_top_level_boxes(bytes).unwrap();
    let meta = parse_meta_box(bytes, top.boxes.iter().find(|b| b.kind == META).unwrap()).unwrap();
    meta.iinf
        .entries
        .iter()
        .filter(|item| item.item_type == Some(FourCC::new(*b"it35")))
        .count()
}

#[test]
fn source_declared_hdr_metadata_reaches_the_published_file() {
    let source = metadata_bearing_source();
    let runtime = PortableRuntime::new();
    let request = ConversionRequest {
        hdr_profile: HdrExportProfile::Bt2020Pq,
        ..ConversionRequest::default()
    };
    let receipt = runtime
        .convert_proxdr_bytes(&source, request, |_| {})
        .expect("conversion of a metadata-bearing source must succeed");

    assert_eq!(receipt.plan.hdr_metadata.origin, HdrMetadataOrigin::Source);
    assert!(receipt.plan.hdr_metadata.carries_dynamic_metadata());

    // The published bytes must declare exactly the source carriers, once each.
    let observed = xdremux_heif::extract_hdr_metadata(&receipt.bytes)
        .expect("published HDR metadata must be readable");
    assert_eq!(
        observed.static_metadata,
        HdrStaticMetadata {
            mastering_display: Some(mastering()),
            content_light_level: Some(content_light()),
        }
    );
    assert_eq!(observed.registered_metadata, Some(expected_registered()));
    assert_eq!(it35_item_count(&receipt.bytes), 1);

    // The profile check and the decoded reconstruction still pass with carriers.
    let profile = xdremux_heif::validate_hdr_gain_map_profile(&receipt.bytes, HdrTransfer::Pq)
        .expect("published profile must validate");
    assert_eq!(profile.static_metadata, observed.static_metadata);
    assert_eq!(profile.registered_metadata, observed.registered_metadata);
}

#[test]
fn the_compatible_layout_also_keeps_source_carriers() {
    let source = metadata_bearing_source();
    let runtime = PortableRuntime::new();
    let receipt = runtime
        .convert_proxdr_bytes(&source, ConversionRequest::default(), |_| {})
        .expect("compatible conversion of a metadata-bearing source must succeed");

    assert_eq!(receipt.plan.hdr_metadata.origin, HdrMetadataOrigin::Source);
    // The consumer layout has no explicit BT.2020 profile; its carriers still
    // describe the reconstructed image and must not be dropped.
    xdremux_heif::validate_gain_map_structure(&receipt.bytes)
        .expect("compatible layout must stay structurally valid");
    let observed = xdremux_heif::extract_hdr_metadata(&receipt.bytes).unwrap();
    assert_eq!(
        observed.static_metadata,
        HdrStaticMetadata {
            mastering_display: Some(mastering()),
            content_light_level: Some(content_light()),
        }
    );
    assert_eq!(observed.registered_metadata, Some(expected_registered()));
}

#[test]
fn a_source_without_hdr_metadata_gains_none() {
    let source = fixture("proxdr/oppo/find-x9-ultra/uhdr-master-v1-01.heic");
    let runtime = PortableRuntime::new();
    let request = ConversionRequest {
        hdr_profile: HdrExportProfile::Bt2020Pq,
        ..ConversionRequest::default()
    };
    let receipt = runtime
        .convert_proxdr_bytes(&source, request, |_| {})
        .expect("conversion of a real fixture must succeed");

    assert_eq!(receipt.plan.hdr_metadata.origin, HdrMetadataOrigin::Absent);
    assert!(receipt.plan.hdr_metadata.is_empty());
    let observed = xdremux_heif::extract_hdr_metadata(&receipt.bytes).unwrap();
    assert!(observed.is_empty());
    assert_eq!(it35_item_count(&receipt.bytes), 0);
}

#[test]
fn a_conflicting_source_does_not_replace_an_existing_output() {
    let mut source = metadata_bearing_source();
    let position = source
        .windows(4)
        .position(|window| window == b"mdcv")
        .expect("the authored source declares a mastering display");
    source[position + 4 + 16 + 3] ^= 0x40;

    static UNIQUE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let work = std::env::temp_dir().join(format!(
        "xdremux-hdr-metadata-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        UNIQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(&work).unwrap();
    let output = work.join("output.heic");
    fs::write(&output, b"previous-output").unwrap();

    let runtime = PortableRuntime::new();
    let request = ConversionRequest {
        hdr_profile: HdrExportProfile::Bt2020Pq,
        ..ConversionRequest::default()
    };
    assert!(runtime
        .convert_proxdr_file(&source, &output, request, |_| {})
        .is_err());
    assert_eq!(fs::read(&output).unwrap(), b"previous-output");
    fs::remove_dir_all(work).ok();
}

#[test]
fn conflicting_static_carriers_fail_before_publication() {
    let mut source = metadata_bearing_source();
    let position = source
        .windows(4)
        .position(|window| window == b"mdcv")
        .expect("the authored source declares a mastering display");
    // Maximum luminance is the first of the two trailing words of the 24-byte
    // payload. Change it so the registered record disagrees with the property.
    source[position + 4 + 16 + 3] ^= 0x40;
    let error = xdremux_runtime::analyze_proxdr(&source).unwrap_err();
    assert!(error.to_string().contains("mastering display"), "{error}");
}
