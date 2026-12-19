#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::sha256::Sha256;

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Uuid([u8; 16]);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UuidParseError;

impl fmt::Display for UuidParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid UUID string")
    }
}

impl std::error::Error for UuidParseError {}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Hyphenated([u8; 16]);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Simple([u8; 16]);

impl Uuid {
    pub fn new_v4() -> Self {
        let mut bytes = random_16_bytes();
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(bytes)
    }

    pub fn parse_str(input: &str) -> Result<Self, UuidParseError> {
        let raw = input.as_bytes();
        let mut hex = [0_u8; 32];
        match raw.len() {
            32 => hex.copy_from_slice(raw),
            36 => {
                if raw[8] != b'-' || raw[13] != b'-' || raw[18] != b'-' || raw[23] != b'-' {
                    return Err(UuidParseError);
                }
                hex[0..8].copy_from_slice(&raw[0..8]);
                hex[8..12].copy_from_slice(&raw[9..13]);
                hex[12..16].copy_from_slice(&raw[14..18]);
                hex[16..20].copy_from_slice(&raw[19..23]);
                hex[20..32].copy_from_slice(&raw[24..36]);
            }
            _ => return Err(UuidParseError),
        }

        let mut bytes = [0_u8; 16];
        for (i, pair) in hex.as_chunks::<2>().0.iter().enumerate() {
            let hi = decode_hex(pair[0]).ok_or(UuidParseError)?;
            let lo = decode_hex(pair[1]).ok_or(UuidParseError)?;
            bytes[i] = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }

    #[inline]
    pub const fn hyphenated(self) -> Hyphenated {
        Hyphenated(self.0)
    }

    #[inline]
    pub const fn simple(self) -> Simple {
        Simple(self.0)
    }

    #[inline]
    pub const fn get_version_num(self) -> usize {
        (self.0[6] >> 4) as usize
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.hyphenated(), f)
    }
}

impl fmt::Display for Hyphenated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )
    }
}

impl fmt::Display for Simple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

fn decode_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn random_16_bytes() -> [u8; 16] {
    #[cfg(unix)]
    {
        use std::fs::File;
        use std::io::Read;
        if let Ok(mut file) = File::open("/dev/urandom") {
            let mut bytes = [0_u8; 16];
            if file.read_exact(&mut bytes).is_ok() {
                return bytes;
            }
        }
    }

    let mut hasher = Sha256::new();
    for _ in 0..4 {
        let state = RandomState::new();
        let mut h = state.build_hasher();
        let count = FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        h.write_u64(count);
        hasher.update(h.finish().to_le_bytes());
    }
    hasher.update(std::process::id().to_le_bytes());
    if let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) {
        hasher.update(elapsed.as_nanos().to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

#[cfg(test)]
mod tests {
    use super::Uuid;

    #[test]
    fn v4_format_and_parse_roundtrip() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_ne!(a, b);
        assert_eq!(a.get_version_num(), 4);

        let hyphenated = a.hyphenated().to_string();
        assert_eq!(hyphenated.len(), 36);
        assert_eq!(Uuid::parse_str(&hyphenated).unwrap(), a);
        assert_eq!(
            Uuid::parse_str(&hyphenated.to_ascii_uppercase()).unwrap(),
            a
        );

        let simple = a.simple().to_string();
        assert_eq!(simple.len(), 32);
        assert_eq!(Uuid::parse_str(&simple).unwrap(), a);

        assert!(Uuid::parse_str("not-a-uuid").is_err());
        assert!(Uuid::parse_str("00000000-0000-0000-0000-00000000000g").is_err());
    }
}
