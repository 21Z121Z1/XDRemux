use xdremux_hdr::{
    apply_iso_gain_sample, area_resize_linear_rgb, fitted_even_dimensions,
    iso21496_application_weight, AdditionalMapping, DomainPolicy, IsoGainChannel, RgbLut3d,
    SceneLinearRgb, MAX_LUT_EDGE,
};

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn next_unit_f64(state: &mut u64) -> f64 {
    (next_u64(state) >> 11) as f64 * (1.0 / ((1_u64 << 53) as f64))
}

#[test]
fn lut_edge_bounds_and_domain_policy_contract() {
    assert_eq!(MAX_LUT_EDGE, 65);
    assert_eq!(DomainPolicy::default(), DomainPolicy::Reject);
    assert!(
        RgbLut3d::new(1, [0.0; 3], [1.0; 3], vec![[0.0; 3]]).is_err(),
        "LUT edge below 2 must fail closed"
    );
    assert!(
        RgbLut3d::new(MAX_LUT_EDGE + 1, [0.0; 3], [1.0; 3], Vec::new()).is_err(),
        "LUT edge above MAX_LUT_EDGE (65 / 274,625 nodes) must fail closed"
    );

    let nodes = vec![
        [0.0_f32, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [1.0, 1.0, 1.0],
    ];
    let lut = RgbLut3d::new(2, [0.0; 3], [1.0; 3], nodes).unwrap();
    let mut rng = 0x1073_D001_u64;
    for _ in 0..128 {
        let out_of_domain = [
            if next_u64(&mut rng).is_multiple_of(2) {
                -0.1 - next_unit_f64(&mut rng)
            } else {
                1.1 + next_unit_f64(&mut rng)
            },
            next_unit_f64(&mut rng),
            next_unit_f64(&mut rng),
        ];
        assert!(
            lut.sample(out_of_domain, DomainPolicy::Reject).is_err(),
            "DomainPolicy::Reject must refuse out-of-domain samples"
        );
        let clamped = lut
            .sample(out_of_domain, DomainPolicy::Clamp)
            .expect("DomainPolicy::Clamp must clamp components to domain edge");
        assert!(clamped
            .iter()
            .all(|v| v.is_finite() && (-1e-6..=1.0 + 1e-6).contains(v)));
    }
}

#[test]
fn additional_mapping_applies_matrix_before_lut() {
    let scale_matrix = [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 2.0]];
    let nodes = vec![[0.5_f32, 0.5, 0.5]; 8];
    let lut = RgbLut3d::new(2, [0.0; 3], [1.0; 3], nodes).unwrap();
    let mapping = AdditionalMapping::new(scale_matrix, Some(lut)).unwrap();
    assert!(
        mapping
            .apply([0.6, 0.1, 0.1], DomainPolicy::Reject)
            .is_err(),
        "matrix runs before LUT so 0.6 * 2.0 = 1.2 must trip Reject on a [0, 1] LUT domain"
    );
    let inside = mapping
        .apply([0.4, 0.4, 0.4], DomainPolicy::Reject)
        .unwrap();
    assert_eq!(inside, [0.5, 0.5, 0.5]);
}

#[test]
fn iso21496_weight_and_gain_sample_follow_inverse_gamma_formula() {
    let mut rng = 0x2149_6001_u64;
    for _ in 0..256 {
        let base = (next_unit_f64(&mut rng) - 0.5) * 4.0;
        let span = 0.05 + next_unit_f64(&mut rng) * 4.0;
        let alt = if next_u64(&mut rng).is_multiple_of(2) {
            base + span
        } else {
            base - span
        };
        let target = base + (next_unit_f64(&mut rng) * 3.0 - 1.0) * (alt - base);
        let weight = iso21496_application_weight(base, alt, target).unwrap();
        assert!(
            (-1.0..=1.0).contains(&weight),
            "application weight {weight} must stay in [-1, 1]"
        );

        let min_log2 = -1.0 + next_unit_f64(&mut rng) * 1.5;
        let max_log2 = min_log2 + next_unit_f64(&mut rng) * 3.0;
        let gamma = 0.25 + next_unit_f64(&mut rng) * 3.5;
        let base_off = next_unit_f64(&mut rng) * 0.05;
        let alt_off = next_unit_f64(&mut rng) * 0.05;
        let ch = IsoGainChannel {
            minimum_log2: min_log2,
            maximum_log2: max_log2,
            gamma,
            base_offset: base_off,
            alternate_offset: alt_off,
        };
        let sdr = next_unit_f64(&mut rng) * 2.0;
        let raw_code = -0.2 + next_unit_f64(&mut rng) * 1.4;
        let got = apply_iso_gain_sample(sdr, raw_code, &ch, weight).unwrap();
        let clamped_code = raw_code.clamp(0.0, 1.0);
        let expected =
            (weight * (min_log2 + clamped_code.powf(1.0 / gamma) * (max_log2 - min_log2))).exp2()
                * (sdr + base_off)
                - alt_off;
        assert!(
            (got - expected).abs() < 1e-11,
            "ISO 21496-1 / CoreImage _flexMap formula requires 1/gamma decode exponent"
        );
    }
}

#[test]
fn fitted_even_dimensions_and_area_resize_preserve_bounds_and_constant_fields() {
    let mut rng = 0xE7E0_2026_u64;
    for _ in 0..128 {
        let w = (next_u64(&mut rng) % 4000) as usize + 2;
        let h = (next_u64(&mut rng) % 4000) as usize + 2;
        let max_edge = (((next_u64(&mut rng) % 1024) + 1) * 2) as u32;
        let (tw, th) = fitted_even_dimensions(w, h, max_edge).unwrap();
        assert_eq!(tw % 2, 0, "target width {tw} must be even");
        assert_eq!(th % 2, 0, "target height {th} must be even");
        assert!(
            tw <= max_edge as usize && th <= max_edge as usize,
            "target ({tw}x{th}) must not exceed maximum_edge {max_edge}"
        );
        if w <= max_edge as usize
            && h <= max_edge as usize
            && w.is_multiple_of(2)
            && h.is_multiple_of(2)
        {
            assert_eq!(
                (tw, th),
                (w, h),
                "already-small even source must not be enlarged to maximum_edge"
            );
        }
    }

    for _ in 0..32 {
        let w = ((next_u64(&mut rng) % 12) + 4) as usize;
        let h = ((next_u64(&mut rng) % 12) + 4) as usize;
        let value = next_unit_f64(&mut rng) as f32 * 4.0;
        let image = SceneLinearRgb {
            width: w,
            height: h,
            samples: vec![value; w * h * 3],
        };
        let resized = area_resize_linear_rgb(&image, 4).unwrap();
        assert!(
            resized.samples.iter().all(|&s| (s - value).abs() < 1e-5),
            "coverage-weighted box resample must preserve constant linear fields"
        );
    }
}
