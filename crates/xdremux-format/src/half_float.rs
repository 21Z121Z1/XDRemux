#![forbid(unsafe_code)]

use std::cmp::Ordering;

#[allow(non_camel_case_types)]
#[derive(Copy, Clone, Debug, Default)]
pub struct f16(u16);

impl f16 {
    pub const ZERO: Self = Self(0x0000);
    pub const ONE: Self = Self(0x3c00);
    pub const NAN: Self = Self(0x7e00);

    #[inline]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn to_bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn from_le_bytes(bytes: [u8; 2]) -> Self {
        Self(u16::from_le_bytes(bytes))
    }

    #[inline]
    pub const fn to_le_bytes(self) -> [u8; 2] {
        self.0.to_le_bytes()
    }

    #[inline]
    pub const fn from_be_bytes(bytes: [u8; 2]) -> Self {
        Self(u16::from_be_bytes(bytes))
    }

    #[inline]
    pub const fn to_be_bytes(self) -> [u8; 2] {
        self.0.to_be_bytes()
    }

    #[inline]
    pub fn from_f32(value: f32) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let mant = bits & 0x007f_ffff;

        if exp == 0xff {
            return if mant == 0 {
                Self(sign | 0x7c00)
            } else {
                Self(sign | 0x7e00 | ((mant >> 13) as u16))
            };
        }

        let unbiased = exp - 127;
        if unbiased > 15 {
            return Self(sign | 0x7c00);
        }
        if unbiased >= -14 {
            let h_exp = (unbiased + 15) as u32;
            let round_bit = 0x0000_1000_u32;
            let sticky = mant & 0x0000_0fff_u32;
            let lsb = (mant >> 13) & 1;
            let inc = u32::from((mant & round_bit) != 0 && (sticky != 0 || lsb != 0));
            let rounded = (h_exp << 10) + (mant >> 13) + inc;
            return Self(sign | (rounded as u16));
        }
        if unbiased >= -25 {
            let sig = 0x0080_0000_u32 | mant;
            let shift = (-1 - unbiased) as u32;
            let half_ulp = 1_u32 << (shift - 1);
            let rem = sig & ((1_u32 << shift) - 1);
            let q = sig >> shift;
            let round_up = rem > half_ulp || (rem == half_ulp && (q & 1) != 0);
            let res = q + u32::from(round_up);
            return Self(sign | (res as u16));
        }

        Self(sign)
    }

    #[inline]
    pub fn from_f64(value: f64) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 48) & 0x8000) as u16;
        let exp = ((bits >> 52) & 0x7ff) as i32;
        let mant = bits & 0x000f_ffff_ffff_ffff;

        if exp == 0x7ff {
            return if mant == 0 {
                Self(sign | 0x7c00)
            } else {
                Self(sign | 0x7e00 | ((mant >> 42) as u16))
            };
        }

        let unbiased = exp - 1023;
        if unbiased > 15 {
            return Self(sign | 0x7c00);
        }
        if unbiased >= -14 {
            let h_exp = (unbiased + 15) as u64;
            let round_bit = 1_u64 << 41;
            let sticky = mant & ((1_u64 << 41) - 1);
            let lsb = (mant >> 42) & 1;
            let inc = u64::from((mant & round_bit) != 0 && (sticky != 0 || lsb != 0));
            let rounded = (h_exp << 10) + (mant >> 42) + inc;
            return Self(sign | (rounded as u16));
        }
        if unbiased >= -25 {
            let sig = (1_u64 << 52) | mant;
            let shift = (28 - unbiased) as u32;
            let half_ulp = 1_u64 << (shift - 1);
            let rem = sig & ((1_u64 << shift) - 1);
            let q = sig >> shift;
            let round_up = rem > half_ulp || (rem == half_ulp && (q & 1) != 0);
            let res = q + u64::from(round_up);
            return Self(sign | (res as u16));
        }

        Self(sign)
    }

    #[inline]
    pub fn to_f32(self) -> f32 {
        let sign = u32::from(self.0 & 0x8000) << 16;
        let exp = u32::from((self.0 >> 10) & 0x1f);
        let mant = u32::from(self.0 & 0x03ff);

        if exp == 0 {
            if mant == 0 {
                return f32::from_bits(sign);
            }
            let shift = mant.leading_zeros() - 21;
            let f_exp = (113 - shift) << 23;
            let f_mant = ((mant << shift) & 0x03ff) << 13;
            return f32::from_bits(sign | f_exp | f_mant);
        }
        if exp == 0x1f {
            return if mant == 0 {
                f32::from_bits(sign | 0x7f80_0000)
            } else {
                f32::from_bits(sign | 0x7fc0_0000 | (mant << 13))
            };
        }

        f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
    }

    #[inline]
    pub fn to_f64(self) -> f64 {
        f64::from(self.to_f32())
    }
}

impl PartialEq for f16 {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.to_f32() == other.to_f32()
    }
}

impl PartialOrd for f16 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.to_f32().partial_cmp(&other.to_f32())
    }
}

#[cfg(test)]
mod tests {
    use super::f16;

    #[test]
    fn roundtrip_all_non_nan_bit_patterns() {
        for bits in 0_u16..=u16::MAX {
            let h = f16::from_bits(bits);
            let f32_val = h.to_f32();
            let f64_val = h.to_f64();
            if (bits & 0x7fff) > 0x7c00 {
                assert!(f32_val.is_nan());
                assert!(f64_val.is_nan());
                assert!(f16::from_f32(f32_val).to_f32().is_nan());
                assert!(f16::from_f64(f64_val).to_f64().is_nan());
            } else {
                assert_eq!(f16::from_f32(f32_val).to_bits(), bits);
                assert_eq!(f16::from_f64(f64_val).to_bits(), bits);
            }
        }
    }

    #[test]
    fn ieee754_boundary_and_ties_to_even() {
        assert_eq!(f16::from_f32(0.0).to_bits(), 0x0000);
        assert_eq!(f16::from_f32(-0.0).to_bits(), 0x8000);
        assert_eq!(f16::from_f32(1.0).to_bits(), 0x3c00);
        assert_eq!(f16::from_f32(65504.0).to_bits(), 0x7bff);
        assert_eq!(f16::from_f32(65520.0).to_bits(), 0x7c00);
        assert_eq!(f16::from_f32(f32::INFINITY).to_bits(), 0x7c00);
        assert_eq!(f16::from_f32(f32::NEG_INFINITY).to_bits(), 0xfc00);
        assert_eq!(f16::from_bits(0x0001).to_f32(), 2.0_f32.powi(-24));
        assert_eq!(f16::from_f32(2.0_f32.powi(-25)).to_bits(), 0x0000);
        assert_eq!(f16::from_f32(2.0_f32.powi(-25) * 1.0001).to_bits(), 0x0001);
        assert_eq!(f16::from_f64(2.0_f64.powi(-25)).to_bits(), 0x0000);
        assert_eq!(
            f16::from_f64(2.0_f64.powi(-25) * 1.0000001).to_bits(),
            0x0001
        );
        assert!(f16::NAN.to_f32().is_nan());
    }
}
