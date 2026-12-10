use xdremux_metadata::{
    make_apple_portrait_focus_xmp, ContentLightLevel, HdrStaticMetadata, HdrTransfer,
    MasteringDisplay,
};

#[path = "../../test_support/deterministic.rs"]
mod deterministic;
use deterministic::next_u64;

fn valid_xy(state: &mut u64) -> [u16; 2] {
    let y = ((next_u64(state) % 49_999) + 1) as u16;
    let x = (next_u64(state) % u64::from(50_000 - y)) as u16;
    [x, y]
}

fn random_mastering_display(state: &mut u64) -> MasteringDisplay {
    let max_lum = ((next_u64(state) % 100_000_000) + 2) as u32;
    let min_lum = (next_u64(state) % u64::from(max_lum)) as u32;
    MasteringDisplay {
        primaries: [valid_xy(state), valid_xy(state), valid_xy(state)],
        white_point: valid_xy(state),
        maximum_luminance: max_lum,
        minimum_luminance: min_lum,
    }
}

#[test]
fn mastering_display_mdcv_roundtrips_and_retains_source_primary_order() {
    let mut rng = 0xADCD_0001_u64;
    for _ in 0..128 {
        let display = random_mastering_display(&mut rng);
        let payload = display
            .to_mdcv_payload()
            .expect("valid CIE xy primaries and ordered luminance bounds must encode");
        assert_eq!(payload.len(), 24, "mdcv payload is always 24 bytes");
        let decoded = MasteringDisplay::from_mdcv_payload(&payload)
            .expect("encoded mdcv payload must decode back");
        assert_eq!(
            decoded, display,
            "mdcv encode/decode must preserve exact primaries array order and luminance units"
        );
    }
}

#[test]
fn mastering_display_rejects_invalid_chromaticity_luminance_and_wrong_lengths() {
    let mut rng = 0xBAD0_ADCD_u64;
    for len in 0..40 {
        if len == 24 {
            continue;
        }
        let bytes: Vec<u8> = (0..len)
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();
        assert!(
            MasteringDisplay::from_mdcv_payload(&bytes).is_err(),
            "mdcv payload of length {len} must fail closed"
        );
    }
    let mut reversed = random_mastering_display(&mut rng);
    reversed.minimum_luminance = reversed.maximum_luminance;
    assert!(
        reversed.validate().is_err(),
        "equal or reversed mastering luminance bounds must be rejected"
    );
    let mut zero_y = random_mastering_display(&mut rng);
    zero_y.white_point = [15_000, 0];
    assert!(
        zero_y.validate().is_err(),
        "zero CIE y chromaticity must be rejected"
    );
}

#[test]
fn content_light_level_clli_roundtrips_and_distinguishes_zero_from_absent() {
    let mut rng = 0xC111_0002_u64;
    let zero_cll = ContentLightLevel {
        maximum_content_light_level: 0,
        maximum_frame_average_light_level: 0,
    };
    let declared_zero = HdrStaticMetadata {
        mastering_display: None,
        content_light_level: Some(zero_cll),
    };
    assert!(
        !declared_zero.is_empty(),
        "a declared zero content light level is not absent"
    );
    assert!(
        HdrStaticMetadata::default().is_empty(),
        "metadata with neither component declared must report empty"
    );
    for _ in 0..128 {
        let max_cll = (next_u64(&mut rng) % 10_000) as u16;
        let max_fall = if max_cll == 0 {
            (next_u64(&mut rng) % 10_000) as u16
        } else {
            (next_u64(&mut rng) % (u64::from(max_cll) + 1)) as u16
        };
        let cll = ContentLightLevel {
            maximum_content_light_level: max_cll,
            maximum_frame_average_light_level: max_fall,
        };
        let payload = cll.to_clli_payload().expect("valid clli must encode");
        assert_eq!(ContentLightLevel::from_clli_payload(&payload).unwrap(), cll);
    }
    assert_eq!(HdrTransfer::Pq.cicp(), 16);
    assert_eq!(HdrTransfer::Hlg.cicp(), 18);
}

#[test]
fn hdr_static_metadata_merge_keeps_single_carrier_and_rejects_conflicts() {
    let mut rng = 0xAE09_0003_u64;
    for _ in 0..64 {
        let md_a = random_mastering_display(&mut rng);
        let mut md_b = md_a.clone();
        md_b.maximum_luminance = md_a.maximum_luminance.saturating_add(1);
        let cll = ContentLightLevel {
            maximum_content_light_level: 1000,
            maximum_frame_average_light_level: 400,
        };
        let left = HdrStaticMetadata {
            mastering_display: Some(md_a.clone()),
            content_light_level: None,
        };
        let right = HdrStaticMetadata {
            mastering_display: None,
            content_light_level: Some(cll),
        };
        let merged = left.merge(&right).expect("disjoint carriers must merge");
        assert_eq!(merged.mastering_display, Some(md_a.clone()));
        assert_eq!(merged.content_light_level, Some(cll));
        assert_eq!(
            left.merge(&left)
                .expect("identical declarations must merge"),
            left
        );
        let conflict = HdrStaticMetadata {
            mastering_display: Some(md_b),
            content_light_level: None,
        };
        assert!(
            left.merge(&conflict).is_err(),
            "conflicting mastering display declarations must fail closed"
        );
    }
}

#[test]
fn apple_portrait_focus_xmp_always_emits_xml_with_coordinates() {
    let mut rng = 0xF0C0_5004_u64;
    for _ in 0..32 {
        let x = ((next_u64(&mut rng) % 800) + 100) as f64 / 1000.0;
        let y = ((next_u64(&mut rng) % 800) + 100) as f64 / 1000.0;
        let bytes = make_apple_portrait_focus_xmp(4032, 3024, x, y, 0.1, 0.1)
            .expect("valid normalized focus rect must render XMP");
        let xmp = String::from_utf8(bytes).expect("portrait focus XMP must be valid UTF-8");
        for (tag, expected) in [
            ("stArea:x", x),
            ("stArea:y", y),
            ("stArea:w", 0.1),
            ("stArea:h", 0.1),
        ] {
            let opening = format!("<{tag}>");
            let closing = format!("</{tag}>");
            assert_eq!(xmp.matches(&opening).count(), 1);
            let (_, value) = xmp.split_once(&opening).unwrap();
            let (value, _) = value.split_once(&closing).unwrap();
            let actual: f64 = value.parse().unwrap();
            assert!((actual - expected).abs() <= 5e-10);
        }
        for element in [
            "<mwg-rs:Type>Focus</mwg-rs:Type>",
            "<stDim:w>4032</stDim:w>",
            "<stDim:h>3024</stDim:h>",
            "<stDim:unit>pixel</stDim:unit>",
            "<stArea:unit>normalized</stArea:unit>",
        ] {
            assert_eq!(xmp.matches(element).count(), 1, "{element}");
        }
    }
}
