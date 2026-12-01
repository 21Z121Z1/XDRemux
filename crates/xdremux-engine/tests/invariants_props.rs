use xdremux_engine::{fuse_apple_portrait_hair_mask, fuse_apple_portrait_person_mask, AppleL8Mask};

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn random_mask(state: &mut u64, width: u32, height: u32) -> AppleL8Mask {
    let pixels = (0..(width as usize * height as usize))
        .map(|_| (next_u64(state) & 0xFF) as u8)
        .collect();
    AppleL8Mask::new(width, height, pixels).unwrap()
}

#[test]
fn credible_foreground_accepts_sparse_16px_subjects_regardless_of_image_size() {
    let width = 128_u32;
    let height = 128_u32;
    let mut pixels = vec![0_u8; (width * height) as usize];
    for count in 0..=20 {
        if count > 0 {
            pixels[count - 1] = 128;
        }
        let mask = AppleL8Mask::new(width, height, pixels.clone()).unwrap();
        assert_eq!(
            mask.has_credible_foreground(),
            count >= 16,
            "sparse foreground threshold must be 16 pixels >=128 rather than a percentage"
        );
    }
}

#[test]
fn hair_mask_fusion_never_exceeds_person_matte_outside_vision_and_tracks_high_confidence_flag() {
    let mut rng = 0xAA10_8A12_u64;
    for _ in 0..128 {
        let w = ((next_u64(&mut rng) % 16) + 2) as u32;
        let h = ((next_u64(&mut rng) % 16) + 2) as u32;
        let vision = random_mask(&mut rng, w, h);
        let prior = random_mask(&mut rng, w, h);
        let person = random_mask(&mut rng, w, h);

        let no_prior = fuse_apple_portrait_hair_mask(&vision, None, &person).unwrap();
        assert_eq!(no_prior.mask, vision);
        assert!(!no_prior.prior_added_high_confidence);

        let fused = fuse_apple_portrait_hair_mask(&vision, Some(&prior), &person).unwrap();
        let mut expected_high_conf = false;
        for (((&v, &p), &per), &out) in vision
            .pixels
            .iter()
            .zip(&prior.pixels)
            .zip(&person.pixels)
            .zip(&fused.mask.pixels)
        {
            assert!(out >= v, "hair fusion must never reduce Vision confidence");
            if out > v {
                assert!(
                    out <= per && out <= p,
                    "OPPO hair prior may supplement Vision only inside the fused person matte"
                );
            }
            if v < 128 && out >= 128 {
                expected_high_conf = true;
            }
        }
        assert_eq!(
            fused.prior_added_high_confidence, expected_high_conf,
            "prior_added_high_confidence must hold iff at least one pixel crossed from <128 to >=128"
        );
    }
}

#[test]
fn person_mask_fusion_never_reduces_vision_pixels_and_ignores_disjoint_prior() {
    let mut rng = 0x9E25_0001_u64;
    for _ in 0..64 {
        let w = ((next_u64(&mut rng) % 12) + 4) as u32;
        let h = ((next_u64(&mut rng) % 12) + 4) as u32;
        let vision = random_mask(&mut rng, w, h);
        let prior = random_mask(&mut rng, w, h);
        let fused = fuse_apple_portrait_person_mask(&vision, Some(&prior)).unwrap();
        for (&v, &out) in vision.pixels.iter().zip(&fused.mask.pixels) {
            assert!(
                out >= v,
                "person mask fusion must never attenuate Vision pixels"
            );
        }
        let disjoint_prior = AppleL8Mask::new(
            w,
            h,
            vision
                .pixels
                .iter()
                .map(|&v| if v >= 64 { 0 } else { 255 })
                .collect(),
        )
        .unwrap();
        let rejected = fuse_apple_portrait_person_mask(&vision, Some(&disjoint_prior)).unwrap();
        assert!(
            !rejected.used_prior && rejected.mask == vision,
            "prior with zero overlap against Vision must not be applied"
        );
    }
}
