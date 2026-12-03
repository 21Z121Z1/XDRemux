use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};
use xdremux_motion_photo::{copy_payload_range_with_options, ByteRange};

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

#[test]
fn copy_payload_range_copies_exact_slice_and_preserves_existing_destination_on_failure() {
    let mut rng = 0xA071_0900_u64;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("xdremux_mp_props_{}_{}", std::process::id(), stamp));
    fs::create_dir_all(&dir).unwrap();

    for case in 0..32 {
        let total = ((next_u64(&mut rng) % 4096) + 64) as usize;
        let payload: Vec<u8> = (0..total)
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();
        let src = dir.join(format!("src_{case}.bin"));
        let dst = dir.join(format!("dst_{case}.bin"));
        fs::write(&src, &payload).unwrap();

        let start = (next_u64(&mut rng) % (total as u64 - 1)) as usize;
        let len = ((next_u64(&mut rng) % ((total - start) as u64)) + 1) as usize;
        let buf_size = ((next_u64(&mut rng) % 512) + 1) as usize;
        let range = ByteRange::new(start as u64, (start + len) as u64).unwrap();
        copy_payload_range_with_options(&src, range, &dst, total as u64, buf_size)
            .expect("valid byte range within max_bytes must copy cleanly");
        assert_eq!(
            fs::read(&dst).unwrap(),
            payload[start..start + len],
            "copied range must match source slice byte-for-byte regardless of buffer size"
        );

        let sentinel = b"existing-destination-must-survive-failed-copy".to_vec();
        fs::write(&dst, &sentinel).unwrap();
        let oob = ByteRange::new(start as u64, (total + 8) as u64).unwrap();
        assert!(
            copy_payload_range_with_options(&src, oob, &dst, total as u64 + 100, buf_size).is_err(),
            "out-of-bounds payload range must fail closed"
        );
        assert_eq!(
            fs::read(&dst).unwrap(),
            sentinel,
            "failed copy must leave existing destination file untouched"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}
