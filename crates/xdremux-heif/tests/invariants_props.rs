use xdremux_heif::{extract_hdr_metadata, primary_coded_geometry};

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

#[test]
fn heif_metadata_and_geometry_parsers_do_not_panic_on_arbitrary_bytes() {
    let mut rng = 0x8E1F_B005_u64;
    for case in 0..256_usize {
        let len = (next_u64(&mut rng) % 512) as usize;
        let mut bytes: Vec<u8> = (0..len)
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();
        if case.is_multiple_of(4) && bytes.len() >= 12 {
            bytes[0..4].copy_from_slice(&12_u32.to_be_bytes());
            bytes[4..8].copy_from_slice(b"ftyp");
            bytes[8..12].copy_from_slice(b"heic");
        }
        let _ = extract_hdr_metadata(&bytes);
        let _ = primary_coded_geometry(&bytes);
    }
}

#[test]
fn heif_parsers_reject_missing_meta_even_with_arbitrary_box_payloads() {
    let mut rng = 0x8E1F_B006_u64;
    for length in 0..256_u32 {
        // A complete free box cannot provide the required top-level meta.
        let mut bytes = (length + 8).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"free");
        bytes.extend((0..length).map(|_| (next_u64(&mut rng) & 0xFF) as u8));
        assert!(extract_hdr_metadata(&bytes).is_err());
        assert!(primary_coded_geometry(&bytes).is_err());
    }
}
