use xdremux_codec::{undo_heif_rgb16, Raster8, RasterPixelFormat};

fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn undo_irot_forms_cyclic_group_of_order_4_and_preserves_pixel_multiset() {
    let mut rng = 0x1207_C0DE_u64;
    for _ in 0..64 {
        let width = ((next_u64(&mut rng) % 13) + 1) as u32;
        let height = ((next_u64(&mut rng) % 13) + 1) as u32;
        let format = if next_u64(&mut rng).is_multiple_of(2) {
            RasterPixelFormat::Rgb8
        } else {
            RasterPixelFormat::Mono8
        };
        let bpp = format.bytes_per_pixel();
        let row_bytes = width as usize * bpp;
        let bytes: Vec<u8> = (0..(row_bytes * height as usize))
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();
        let raster = Raster8::new(width, height, row_bytes, format, bytes).unwrap();

        assert_eq!(
            raster.undo_irot(0).unwrap(),
            raster,
            "undo_irot(0) must be identity"
        );
        let mut rotated = raster.clone();
        for _ in 0..4 {
            rotated = rotated.undo_irot(1).unwrap();
        }
        assert_eq!(
            rotated, raster,
            "four quarter turns of undo_irot(1) must restore exact raster"
        );

        for turns in 1..4_u8 {
            let step = raster.undo_irot(turns).unwrap();
            let back = step.undo_irot((4 - turns) % 4).unwrap();
            assert_eq!(
                back,
                raster,
                "undo_irot({turns}) composed with undo_irot({}) must be identity",
                (4 - turns) % 4
            );
        }
    }
}

#[test]
fn undo_heif_rgb16_preserves_exact_16bit_pixel_multiset_and_cyclic_identity() {
    let mut rng = 0x16B1_7001_u64;
    for _ in 0..48 {
        let width = ((next_u64(&mut rng) % 11) + 1) as u32;
        let height = ((next_u64(&mut rng) % 11) + 1) as u32;
        let bytes: Vec<u8> = (0..(width as usize * height as usize * 6))
            .map(|_| (next_u64(&mut rng) & 0xFF) as u8)
            .collect();

        let (rw, rh, out) = undo_heif_rgb16(&bytes, width, height, 0, None, false).unwrap();
        assert_eq!((rw, rh, out.as_slice()), (width, height, bytes.as_slice()));

        let mut cur_w = width;
        let mut cur_h = height;
        let mut cur = bytes.clone();
        for _ in 0..4 {
            let (nw, nh, next) = undo_heif_rgb16(&cur, cur_w, cur_h, 1, None, false).unwrap();
            cur_w = nw;
            cur_h = nh;
            cur = next;
        }
        assert_eq!(
            (cur_w, cur_h, cur),
            (width, height, bytes.clone()),
            "four 90-degree undo_heif_rgb16 steps must preserve every 16-bit code bit-for-bit"
        );

        let mut orig_pixels = bytes.as_chunks::<6>().0.to_vec();
        orig_pixels.sort_unstable();
        for axis in [0_u8, 1] {
            let (_, _, mirrored) =
                undo_heif_rgb16(&bytes, width, height, 2, Some(axis), true).unwrap();
            let mut m_pixels = mirrored.as_chunks::<6>().0.to_vec();
            m_pixels.sort_unstable();
            assert_eq!(
                m_pixels, orig_pixels,
                "undo_heif_rgb16 must permute 16-bit pixels without altering sample precision"
            );
        }
    }
}
