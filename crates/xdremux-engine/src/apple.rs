use std::error::Error;
use std::fmt;

use xdremux_format::FourCC;

/// Apple consumer facts reported by a platform capability adapter.
///
/// These are observations, not platform policy. The adapter reports what
/// ImageIO exposes; the Rust engine decides which facts a product feature
/// requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppleImageAuxiliaryFacts {
    pub iso_gain_map: bool,
    pub disparity: bool,
    pub portrait_effects_matte: bool,
    pub skin_matte: bool,
    pub hair_matte: bool,
    pub teeth_matte: bool,
    pub glasses_matte: bool,
    pub focus_metadata: bool,
}

impl AppleImageAuxiliaryFacts {
    /// Resource contract required for Apple Photos portrait editing output.
    ///
    /// Keep this policy in Rust rather than teaching the platform adapter to
    /// answer a business-level "valid portrait" question.
    pub const fn satisfies_portrait_editing(self) -> bool {
        self.satisfies_portrait_editing_with_gain_map(true)
    }

    /// Resource contract for Apple Photos portrait editing on either HDR (with
    /// ISO Gain Map) or pure SDR (without fabricating a Gain Map) outputs.
    pub const fn satisfies_portrait_editing_with_gain_map(self, expect_hdr_gain_map: bool) -> bool {
        self.iso_gain_map == expect_hdr_gain_map
            && self.disparity
            && self.portrait_effects_matte
            && self.skin_matte
            && self.hair_matte
            && self.teeth_matte
            && self.glasses_matte
            && self.focus_metadata
    }

    /// Resource contract for OPPO-native Portrait, bound to the source mattes.
    ///
    /// This profile publishes only producer-backed resources. Skin, teeth
    /// and glasses are absent instead of being invented when Vision is not used.
    pub const fn satisfies_oppo_native_portrait_resources(
        self,
        expected_portrait: bool,
        expected_hair: bool,
    ) -> bool {
        self.iso_gain_map
            && self.disparity
            && self.portrait_effects_matte == expected_portrait
            && self.hair_matte == expected_hair
            && self.focus_metadata
            && !self.skin_matte
            && !self.teeth_matte
            && !self.glasses_matte
    }
}

/// Semantic image resources used by Apple photo features.
///
/// Product code deals in these roles. Framework class names, selectors, and
/// whether a role currently requires public API or SPI stay behind the Apple
/// adapter and are not part of Rust product policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AppleSemanticRole {
    Person,
    Skin,
    Hair,
    Teeth,
    Glasses,
    Sky,
}

/// Semantic resources required by the current Apple Photos Portrait contract.
///
/// This is product policy. The adapter is given these roles explicitly rather
/// than choosing a feature profile itself.
pub const APPLE_PORTRAIT_SEMANTIC_ROLES: [AppleSemanticRole; 5] = [
    AppleSemanticRole::Person,
    AppleSemanticRole::Skin,
    AppleSemanticRole::Hair,
    AppleSemanticRole::Teeth,
    AppleSemanticRole::Glasses,
];

/// Semantic resources required by the Rust-owned Photographic Styles path.
///
/// This mirrors Apple's Styles-only semantic contract: a person/skin pair is
/// present when Vision finds a credible human subject, alongside the sky
/// matte. The adapter receives this explicit role set; it never chooses the
/// product profile itself.
pub const APPLE_PHOTOGRAPHIC_STYLES_SEMANTIC_ROLES: [AppleSemanticRole; 3] = [
    AppleSemanticRole::Person,
    AppleSemanticRole::Skin,
    AppleSemanticRole::Sky,
];

/// One tightly packed linear 8-bit matte.
///
/// Apple Vision exposes semantic mattes as one-component 8-bit pixel buffers.
/// Keep the framework-specific pixel-buffer object at the adapter boundary;
/// the Rust engine owns the bytes once they cross that boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleL8Mask {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl AppleL8Mask {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, AppleL8MaskError> {
        let expected = mask_len(width, height)?;
        if pixels.len() != expected {
            return Err(AppleL8MaskError::DataSizeMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Legacy Apple-feature product rule for accepting sparse semantic masks.
    ///
    /// A percentage threshold incorrectly rejects distant people and other
    /// genuinely sparse semantics. Sixteen high-confidence pixels is the
    /// smallest producer-proven floor and preserves the established producer
    /// contract.
    pub fn has_credible_foreground(&self) -> bool {
        self.pixels
            .iter()
            .filter(|&&pixel| pixel >= 128)
            .take(16)
            .count()
            >= 16
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppleL8MaskError {
    InvalidGeometry,
    DataSizeMismatch { expected: usize, actual: usize },
    GeometryMismatch,
}

impl fmt::Display for AppleL8MaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGeometry => formatter.write_str("Apple L8 matte geometry is invalid"),
            Self::DataSizeMismatch { expected, actual } => write!(
                formatter,
                "Apple L8 matte has {actual} bytes; expected {expected}"
            ),
            Self::GeometryMismatch => {
                formatter.write_str("Apple L8 mattes do not share the same geometry")
            }
        }
    }
}

impl Error for AppleL8MaskError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplePortraitPersonFusion {
    pub mask: AppleL8Mask,
    pub used_prior: bool,
}

/// Fuse a Vision person matte with the OPPO subject topology prior.
///
/// This is the product policy recovered from the established producer contract:
/// an OPPO prior is accepted only when it has meaningful overlap with Vision.
/// Accepted prior pixels are clipped to a circularly dilated Vision support
/// region before taking the per-pixel maximum. The Apple adapter is therefore
/// responsible only for producing the Vision L8 observation.
pub fn fuse_apple_portrait_person_mask(
    vision: &AppleL8Mask,
    prior: Option<&AppleL8Mask>,
) -> Result<ApplePortraitPersonFusion, AppleL8MaskError> {
    validate_mask(vision)?;
    let Some(prior) = prior else {
        return Ok(ApplePortraitPersonFusion {
            mask: vision.clone(),
            used_prior: false,
        });
    };
    validate_mask(prior)?;
    ensure_same_geometry(vision, prior)?;

    let mut overlap = 0_usize;
    let mut prior_support = 0_usize;
    for (&vision_pixel, &prior_pixel) in vision.pixels.iter().zip(&prior.pixels) {
        if prior_pixel >= 64 {
            prior_support += 1;
            if vision_pixel >= 64 {
                overlap += 1;
            }
        }
    }
    if overlap < 16 || prior_support == 0 {
        return Ok(ApplePortraitPersonFusion {
            mask: vision.clone(),
            used_prior: false,
        });
    }

    let radius = 2.0_f64.max(f64::from(vision.width.min(vision.height)) / 256.0);
    let support = circular_maximum(&vision.pixels, vision.width, vision.height, radius);
    let pixels = vision
        .pixels
        .iter()
        .zip(&prior.pixels)
        .zip(support)
        .map(|((&vision_pixel, &prior_pixel), support_pixel)| {
            vision_pixel.max(prior_pixel.min(support_pixel))
        })
        .collect();

    Ok(ApplePortraitPersonFusion {
        mask: AppleL8Mask {
            width: vision.width,
            height: vision.height,
            pixels,
        },
        used_prior: true,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplePortraitHairFusion {
    pub mask: AppleL8Mask,
    /// Whether the OPPO prior added at least one >=128 pixel that Vision had
    /// below 128. Low-confidence prior changes are preserved even when false,
    /// matching the legacy producer policy exactly.
    pub prior_added_high_confidence: bool,
}

/// Fuse a Vision hair matte with the OPPO hair topology prior.
///
/// The OPPO prior may supplement Vision only inside the already fused person
/// matte. This keeps producer hair topology from leaking into background pixels
/// while preserving Vision as the high-resolution boundary source.
pub fn fuse_apple_portrait_hair_mask(
    vision: &AppleL8Mask,
    prior: Option<&AppleL8Mask>,
    person: &AppleL8Mask,
) -> Result<ApplePortraitHairFusion, AppleL8MaskError> {
    validate_mask(vision)?;
    validate_mask(person)?;
    ensure_same_geometry(vision, person)?;

    let Some(prior) = prior else {
        return Ok(ApplePortraitHairFusion {
            mask: vision.clone(),
            prior_added_high_confidence: false,
        });
    };
    validate_mask(prior)?;
    ensure_same_geometry(vision, prior)?;

    let mut prior_added_high_confidence = false;
    let pixels = vision
        .pixels
        .iter()
        .zip(&prior.pixels)
        .zip(&person.pixels)
        .map(|((&vision_pixel, &prior_pixel), &person_pixel)| {
            let fused = vision_pixel.max(prior_pixel.min(person_pixel));
            if vision_pixel < 128 && fused >= 128 {
                prior_added_high_confidence = true;
            }
            fused
        })
        .collect();

    Ok(ApplePortraitHairFusion {
        mask: AppleL8Mask {
            width: vision.width,
            height: vision.height,
            pixels,
        },
        prior_added_high_confidence,
    })
}

fn mask_len(width: u32, height: u32) -> Result<usize, AppleL8MaskError> {
    if width == 0 || height == 0 {
        return Err(AppleL8MaskError::InvalidGeometry);
    }
    usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or(AppleL8MaskError::InvalidGeometry)
}

fn validate_mask(mask: &AppleL8Mask) -> Result<(), AppleL8MaskError> {
    let expected = mask_len(mask.width, mask.height)?;
    if mask.pixels.len() != expected {
        return Err(AppleL8MaskError::DataSizeMismatch {
            expected,
            actual: mask.pixels.len(),
        });
    }
    Ok(())
}

fn ensure_same_geometry(left: &AppleL8Mask, right: &AppleL8Mask) -> Result<(), AppleL8MaskError> {
    if left.width != right.width || left.height != right.height {
        return Err(AppleL8MaskError::GeometryMismatch);
    }
    Ok(())
}

/// Grayscale morphology maximum with a circular structuring element.
///
/// Each disk span can reuse the maximum of the narrower span. Growing by one
/// pixel requires only three adjacent maxima and can be vectorized across a
/// row. The same horizontal result contributes to both symmetric offsets.
fn circular_maximum(pixels: &[u8], width: u32, height: u32, radius: f64) -> Vec<u8> {
    let width = usize::try_from(width).expect("validated u32 width fits usize");
    let height = usize::try_from(height).expect("validated u32 height fits usize");
    let radius_squared = radius * radius;
    let spans: Vec<_> = (0..=(radius.floor() as usize).min(height - 1))
        .rev()
        .map(|dy| {
            let width = (radius_squared - (dy as f64) * (dy as f64))
                .max(0.0)
                .sqrt()
                .floor() as usize;
            (dy, width)
        })
        .collect();
    let mut output = vec![0_u8; pixels.len()];
    let mut horizontal = vec![0_u8; width];
    let mut expanded = vec![0_u8; width];
    for (source_y, source) in pixels.chunks_exact(width).enumerate() {
        horizontal.copy_from_slice(source);
        let mut span_radius = 0;
        for &(dy, horizontal_radius) in &spans {
            let destination_rows = [
                source_y.checked_sub(dy),
                (dy != 0 && source_y + dy < height).then_some(source_y + dy),
            ];
            if destination_rows.iter().all(Option::is_none) {
                continue;
            }
            while span_radius < horizontal_radius.min(width - 1) {
                expand_horizontal_maximum(&horizontal, &mut expanded);
                std::mem::swap(&mut horizontal, &mut expanded);
                span_radius += 1;
            }
            for output_y in destination_rows.into_iter().flatten() {
                let start = output_y * width;
                for (destination, &value) in
                    output[start..start + width].iter_mut().zip(&horizontal)
                {
                    *destination = (*destination).max(value);
                }
            }
        }
    }
    output
}

fn expand_horizontal_maximum(row: &[u8], output: &mut [u8]) {
    let last = row.len() - 1;
    output[0] = row[0].max(row[1]);
    for (destination, window) in output[1..last].iter_mut().zip(row.windows(3)) {
        *destination = window[0].max(window[1]).max(window[2]);
    }
    output[last] = row[last - 1].max(row[last]);
}

/// ImageIO observations about one ISO Gain Map auxiliary image.
///
/// The platform adapter reports the raw FourCC and geometry. Product policy
/// such as which pixel formats are accepted for Portrait remains in Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppleGainMapFacts {
    pub pixel_format: FourCC,
    pub width: u32,
    pub height: u32,
}

impl AppleGainMapFacts {
    pub fn supports_portrait_source(self) -> bool {
        matches!(self.pixel_format.as_bytes(), b"444f" | b"L008")
    }

    pub const fn has_geometry(self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(width: u32, height: u32, pixels: Vec<u8>) -> AppleL8Mask {
        AppleL8Mask::new(width, height, pixels).unwrap()
    }

    fn index(width: usize, x: usize, y: usize) -> usize {
        y * width + x
    }

    #[test]
    fn portrait_policy_requires_the_complete_auxiliary_resource_set() {
        let complete = AppleImageAuxiliaryFacts {
            iso_gain_map: true,
            disparity: true,
            portrait_effects_matte: true,
            skin_matte: true,
            hair_matte: true,
            teeth_matte: true,
            glasses_matte: true,
            focus_metadata: true,
        };
        assert!(complete.satisfies_portrait_editing());

        let missing_glasses = AppleImageAuxiliaryFacts {
            glasses_matte: false,
            ..complete
        };
        assert!(!missing_glasses.satisfies_portrait_editing());
    }

    #[test]
    fn oppo_native_portrait_contract_accepts_only_producer_backed_resources() {
        let c = AppleImageAuxiliaryFacts {
            iso_gain_map: true,
            disparity: true,
            portrait_effects_matte: true,
            skin_matte: false,
            hair_matte: true,
            teeth_matte: false,
            glasses_matte: false,
            focus_metadata: true,
        };
        assert!(c.satisfies_oppo_native_portrait_resources(true, true));
        assert!(!c.satisfies_portrait_editing());
        assert!(!AppleImageAuxiliaryFacts {
            skin_matte: true,
            ..c
        }
        .satisfies_oppo_native_portrait_resources(true, true));
        assert!(!AppleImageAuxiliaryFacts {
            hair_matte: false,
            ..c
        }
        .satisfies_oppo_native_portrait_resources(true, true));
    }

    #[test]
    fn oppo_native_portrait_contract_binds_every_optional_resource() {
        for portrait in [false, true] {
            for hair in [false, true] {
                let facts = AppleImageAuxiliaryFacts {
                    iso_gain_map: true,
                    disparity: true,
                    focus_metadata: true,
                    portrait_effects_matte: portrait,
                    hair_matte: hair,
                    ..AppleImageAuxiliaryFacts::default()
                };
                assert!(facts.satisfies_oppo_native_portrait_resources(portrait, hair));
                assert!(!facts.satisfies_portrait_editing());
                for changed in [
                    AppleImageAuxiliaryFacts {
                        iso_gain_map: false,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        disparity: false,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        focus_metadata: false,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        portrait_effects_matte: !portrait,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        hair_matte: !hair,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        skin_matte: true,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        teeth_matte: true,
                        ..facts
                    },
                    AppleImageAuxiliaryFacts {
                        glasses_matte: true,
                        ..facts
                    },
                ] {
                    assert!(!changed.satisfies_oppo_native_portrait_resources(portrait, hair));
                }
            }
        }
    }

    #[test]
    fn portrait_semantic_contract_is_explicit_and_stable() {
        assert_eq!(
            APPLE_PORTRAIT_SEMANTIC_ROLES,
            [
                AppleSemanticRole::Person,
                AppleSemanticRole::Skin,
                AppleSemanticRole::Hair,
                AppleSemanticRole::Teeth,
                AppleSemanticRole::Glasses,
            ]
        );
    }

    #[test]
    fn l8_mask_rejects_invalid_shape() {
        assert_eq!(
            AppleL8Mask::new(2, 2, vec![0; 3]),
            Err(AppleL8MaskError::DataSizeMismatch {
                expected: 4,
                actual: 3,
            })
        );
        assert_eq!(
            AppleL8Mask::new(0, 2, Vec::new()),
            Err(AppleL8MaskError::InvalidGeometry)
        );
    }

    #[test]
    fn credible_foreground_requires_sixteen_high_confidence_pixels() {
        let mut fifteen = vec![128_u8; 16];
        fifteen[15] = 127;
        assert!(!mask(16, 1, fifteen).has_credible_foreground());
        assert!(mask(16, 1, vec![128; 16]).has_credible_foreground());
        assert!(!mask(16, 1, vec![127; 16]).has_credible_foreground());
    }

    #[test]
    fn portrait_person_prior_is_ignored_without_legacy_overlap_threshold() {
        let mut vision = vec![0_u8; 81];
        for y in 0..4 {
            for x in 0..4 {
                vision[index(9, x, y)] = 255;
            }
        }
        let mut prior = vec![0_u8; 81];
        for y in 5..9 {
            for x in 5..9 {
                prior[index(9, x, y)] = 255;
            }
        }
        let vision = mask(9, 9, vision);
        let prior = mask(9, 9, prior);

        let fusion = fuse_apple_portrait_person_mask(&vision, Some(&prior)).unwrap();
        assert!(!fusion.used_prior);
        assert_eq!(fusion.mask, vision);
    }

    #[test]
    fn portrait_person_prior_is_clipped_to_dilated_vision_support() {
        let mut vision = vec![0_u8; 81];
        let mut prior = vec![0_u8; 81];
        for y in 2..6 {
            for x in 2..6 {
                vision[index(9, x, y)] = 255;
                prior[index(9, x, y)] = 255;
            }
        }
        prior[index(9, 7, 3)] = 200;
        prior[index(9, 8, 8)] = 200;
        let vision = mask(9, 9, vision);
        let prior = mask(9, 9, prior);

        let fusion = fuse_apple_portrait_person_mask(&vision, Some(&prior)).unwrap();
        assert!(fusion.used_prior);
        assert_eq!(fusion.mask.pixels[index(9, 7, 3)], 200);
        assert_eq!(fusion.mask.pixels[index(9, 8, 8)], 0);
    }

    #[test]
    fn portrait_hair_without_prior_is_vision_only() {
        let vision = mask(2, 2, vec![0, 64, 128, 255]);
        let person = mask(2, 2, vec![255; 4]);

        let fusion = fuse_apple_portrait_hair_mask(&vision, None, &person).unwrap();
        assert_eq!(fusion.mask, vision);
        assert!(!fusion.prior_added_high_confidence);
    }

    #[test]
    fn portrait_hair_prior_is_gated_by_fused_person_matte() {
        let vision = mask(2, 2, vec![0, 0, 180, 0]);
        let prior = mask(2, 2, vec![255, 255, 255, 64]);
        let person = mask(2, 2, vec![255, 0, 200, 255]);

        let fusion = fuse_apple_portrait_hair_mask(&vision, Some(&prior), &person).unwrap();
        assert_eq!(fusion.mask.pixels, vec![255, 0, 200, 64]);
        assert!(fusion.prior_added_high_confidence);
    }

    #[test]
    fn portrait_hair_preserves_low_confidence_prior_without_claiming_acceptance() {
        let vision = mask(2, 2, vec![0, 10, 20, 30]);
        let prior = mask(2, 2, vec![100, 90, 80, 70]);
        let person = mask(2, 2, vec![100; 4]);

        let fusion = fuse_apple_portrait_hair_mask(&vision, Some(&prior), &person).unwrap();
        assert_eq!(fusion.mask.pixels, vec![100, 90, 80, 70]);
        assert!(!fusion.prior_added_high_confidence);
    }

    #[test]
    fn portrait_hair_requires_shared_geometry() {
        let vision = mask(2, 2, vec![0; 4]);
        let person = mask(1, 4, vec![0; 4]);
        assert_eq!(
            fuse_apple_portrait_hair_mask(&vision, None, &person),
            Err(AppleL8MaskError::GeometryMismatch)
        );
    }

    #[test]
    fn morphology_support_uses_a_disk_not_a_square() {
        let mut pixels = vec![0_u8; 49];
        pixels[index(7, 3, 3)] = 255;
        let dilated = circular_maximum(&pixels, 7, 7, 2.0);

        assert_eq!(dilated[index(7, 5, 3)], 255);
        assert_eq!(dilated[index(7, 4, 4)], 255);
        assert_eq!(dilated[index(7, 5, 5)], 0);
    }

    #[test]
    fn morphology_matches_the_exact_disk_at_edges_and_fractional_radii() {
        for (width, height) in [(1_usize, 7_usize), (8, 1), (19, 13)] {
            let pixels: Vec<_> = (0..width * height)
                .map(|i| ((i * 191 + i * i * 17) % 251) as u8)
                .collect();
            for radius in [0.0_f64, 1.0, 2.0, 3.875, 5.0, 21.5] {
                let maximum = circular_maximum(&pixels, width as u32, height as u32, radius);
                for (i, &actual) in maximum.iter().enumerate() {
                    let expected = pixels
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| {
                            let dx = (i % width).abs_diff(j % width) as f64;
                            let dy = (i / width).abs_diff(j / width) as f64;
                            dx * dx + dy * dy <= radius * radius
                        })
                        .map(|(_, &value)| value)
                        .max()
                        .unwrap();
                    assert_eq!(
                        actual, expected,
                        "{width}x{height}, radius {radius}, pixel {i}"
                    );
                }
            }
        }
    }

    #[test]
    fn portrait_source_gain_map_policy_accepts_only_observed_apple_formats() {
        for pixel_format in [FourCC::new(*b"444f"), FourCC::new(*b"L008")] {
            let facts = AppleGainMapFacts {
                pixel_format,
                width: 1024,
                height: 768,
            };
            assert!(facts.supports_portrait_source());
            assert!(facts.has_geometry(1024, 768));
        }

        let unsupported = AppleGainMapFacts {
            pixel_format: FourCC::new(*b"420f"),
            width: 1024,
            height: 768,
        };
        assert!(!unsupported.supports_portrait_source());
    }
}
