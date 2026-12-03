use xdremux_format::dual_jpeg::{
    split_icc_app2, strip_assembly_owned_segments, MAX_APP_SEGMENT_PAYLOAD,
};
use xdremux_format::jpeg::probe_frame_profile;
use xdremux_format::scan_jpeg_images;

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

fn random_bytes(state: &mut u64, len: usize) -> Vec<u8> {
    (0..len).map(|_| (next_u64(state) & 0xFF) as u8).collect()
}

#[test]
fn jpeg_parsers_do_not_panic_on_arbitrary_bytes() {
    let mut rng = 0xF02A_7001_u64;
    for case in 0..256_usize {
        let len = (next_u64(&mut rng) % 512) as usize;
        let mut bytes = random_bytes(&mut rng, len);
        if case.is_multiple_of(3) && bytes.len() >= 2 {
            bytes[0] = 0xFF;
            bytes[1] = 0xD8;
        }
        let _ = probe_frame_profile(&bytes);
        let _ = scan_jpeg_images(&bytes);
        let _ = strip_assembly_owned_segments(&bytes);
    }
}

#[test]
fn jpeg_parsers_reject_known_invalid_marker_streams() {
    for bytes in [
        b"".as_slice(),
        b"not a JPEG",
        b"\xff\xd8",
        b"\xff\xd8\xff\xe1\x00\x10\x01",
    ] {
        assert!(probe_frame_profile(bytes).is_err());
        assert!(scan_jpeg_images(bytes).is_err());
        assert!(strip_assembly_owned_segments(bytes).is_err());
    }
}

#[test]
fn jpeg_sof_unusual_sampling_reports_none_instead_of_forcing_42x() {
    let mut rng = 0x50F0_1234_u64;
    for _ in 0..64 {
        let h1 = ((next_u64(&mut rng) % 3) + 2) as u8;
        let v1 = ((next_u64(&mut rng) % 3) + 2) as u8;
        let h2 = 3_u8;
        let v2 = 1_u8;
        let payload: Vec<u8> = vec![
            8,
            0,
            16,
            0,
            16,
            3,
            1,
            (h1 << 4) | v1,
            0,
            2,
            (h2 << 4) | v2,
            1,
            3,
            (h2 << 4) | v2,
            1,
        ];
        let seg_len = (payload.len() + 2) as u16;
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0];
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(&payload);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let profile = probe_frame_profile(&jpeg)
            .expect("valid 3-component SOF with unusual sampling factors must remain inspectable");
        assert_eq!(profile.component_count(), 3);
        assert_eq!(
            profile.chroma_sampling, None,
            "unusual component layouts must report None rather than silently forcing a 4:2:x class"
        );
    }
}

#[test]
fn split_icc_app2_respects_65533_byte_limit_sequence_order_and_roundtrips() {
    let mut rng = 0x1CC0_A992_u64;
    let sizes = [1_usize, 17, 1024, 65_519, 65_520, 131_038, 131_039, 200_000];
    for &size in &sizes {
        let profile = random_bytes(&mut rng, size);
        let chunks = split_icc_app2(&profile).expect("non-empty ICC profile must split into APP2");
        assert!(
            !chunks.is_empty() && chunks.len() <= 255,
            "ICC APP2 chunk count must fit in one-byte carrier sequence count"
        );
        let total = chunks.len() as u8;
        let mut reassembled = Vec::with_capacity(size);
        for (idx, chunk) in chunks.iter().enumerate() {
            assert!(
                chunk.len() <= MAX_APP_SEGMENT_PAYLOAD,
                "APP2 payload {} exceeds 65,533-byte JPEG segment limit",
                chunk.len()
            );
            assert_eq!(
                &chunk[..12],
                b"ICC_PROFILE\0",
                "ICC APP2 chunk must start with ICC_PROFILE\\0 identifier"
            );
            assert_eq!(chunk[12], (idx + 1) as u8, "sequence number is 1-based");
            assert_eq!(chunk[13], total, "chunk count must match total chunks");
            reassembled.extend_from_slice(&chunk[14..]);
        }
        assert_eq!(
            reassembled, profile,
            "concatenated APP2 chunk payloads must roundtrip the ICC profile byte-for-byte"
        );
    }
    assert!(
        split_icc_app2(&[]).is_err(),
        "empty ICC profile must be rejected rather than emitting zero-byte APP2 chunks"
    );
}
