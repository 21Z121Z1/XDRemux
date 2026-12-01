use xdremux_container::{
    extract_oppo_portrait_source, is_oppo_compact_tail_entry, is_oppo_portrait_editing_tail_entry,
    is_oppo_private_hdr_tail_entry, is_oppo_private_uhdr_tail_entry, is_oppo_watermark_tail_entry,
    OPPO_CAMERA_PORTRAIT_EDITING_ENTRY_NAMES, OPPO_CAMERA_WATERMARK_AUXILIARY_ENTRY_NAMES,
    OPPO_PRIVATE_UHDR_TAIL_ENTRY_NAMES,
};

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

#[test]
fn oppo_tail_entry_classifiers_cover_declared_constants_without_false_positives() {
    for &name in OPPO_PRIVATE_UHDR_TAIL_ENTRY_NAMES {
        assert!(
            is_oppo_private_uhdr_tail_entry(name) && is_oppo_private_hdr_tail_entry(name),
            "every declared UHDR entry {name} must satisfy both UHDR and HDR predicates"
        );
    }
    for &name in OPPO_CAMERA_PORTRAIT_EDITING_ENTRY_NAMES {
        assert!(
            is_oppo_portrait_editing_tail_entry(name),
            "portrait editing predicate must match declared constant {name}"
        );
    }
    for &name in OPPO_CAMERA_WATERMARK_AUXILIARY_ENTRY_NAMES {
        assert!(
            is_oppo_watermark_tail_entry(name),
            "watermark predicate must match declared constant {name}"
        );
    }
    for unknown in ["", "unknown.bin", "depth.raw", "random_vendor_blob"] {
        assert!(!is_oppo_private_uhdr_tail_entry(unknown));
        assert!(!is_oppo_portrait_editing_tail_entry(unknown));
        assert!(!is_oppo_watermark_tail_entry(unknown));
        assert!(!is_oppo_compact_tail_entry(unknown));
    }
}

#[test]
fn oppo_portrait_extractor_fails_closed_without_panicking_on_arbitrary_bytes() {
    let mut rng = 0x0990_C017_u64;
    for _ in 0..256 {
        let len = (next_u64(&mut rng) % 512) as usize;
        let bytes: Vec<u8> = (0..len)
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();
        assert!(
            extract_oppo_portrait_source(&bytes).is_err(),
            "arbitrary non-HEIF bytes must fail closed instead of panicking or fabricating portrait blocks"
        );
    }
}
