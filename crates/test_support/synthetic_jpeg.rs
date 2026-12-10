use jpeg_encoder::{ColorType, Encoder};

pub fn tiny_rgb_jpeg(width: u8, height: u8) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 3);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[
                x.saturating_mul(16),
                y.saturating_mul(16),
                x.saturating_add(y).saturating_mul(8),
            ]);
        }
    }
    let mut jpeg = Vec::new();
    Encoder::new(&mut jpeg, 100)
        .encode(&pixels, u16::from(width), u16::from(height), ColorType::Rgb)
        .expect("synthetic JPEG encoding must succeed");
    jpeg
}
