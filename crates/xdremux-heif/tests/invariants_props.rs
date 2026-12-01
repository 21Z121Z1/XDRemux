use xdremux_heif::{extract_hdr_metadata, primary_coded_geometry};

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

#[test]
fn heif_metadata_and_geometry_parsers_fail_closed_on_arbitrary_or_truncated_boxes() {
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
