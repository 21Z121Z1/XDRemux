//! Checked, single-strip DNG preview and profile tags. Offsets are relative to
//! the enclosing TIFF, never to a JPEG found by scanning the RAW tile bytes.
use crate::error::{FormatError, Result};
use std::collections::BTreeMap;

fn invalid(message: impl Into<String>) -> FormatError {
    FormatError::invalid("DNG TIFF", message)
}

#[derive(Debug)]
pub struct Directory<'a> {
    data: &'a [u8],
    tags: BTreeMap<u16, &'a [u8]>,
}

impl<'a> Directory<'a> {
    pub fn root(data: &'a [u8]) -> Result<Self> {
        if !data.starts_with(b"II*\0") || data.len() < 8 {
            return Err(invalid("expected a little-endian classic TIFF header"));
        }
        Self::at(data, u32::from_le_bytes(data[4..8].try_into().unwrap()))
    }

    fn at(data: &'a [u8], offset: u32) -> Result<Self> {
        let body = data
            .get(offset as usize..)
            .filter(|b| offset >= 8 && b.len() >= 6)
            .ok_or_else(|| invalid("invalid IFD offset"))?;
        let n = u16::from_le_bytes([body[0], body[1]]) as usize;
        let records = body
            .get(2..2 + n * 12 + 4)
            .ok_or_else(|| invalid("truncated IFD"))?;
        let mut tags = BTreeMap::new();
        for entry in records.as_chunks::<12>().0 {
            let tag = u16::from_le_bytes([entry[0], entry[1]]);
            if tags.insert(tag, &entry[2..]).is_some() {
                return Err(invalid(format!("duplicate tag {tag}")));
            }
        }
        Ok(Self { data, tags })
    }

    pub fn sub_ifd(&self) -> Result<Self> {
        Self::at(self.data, self.integer(330)?)
    }

    pub fn has(&self, tag: u16) -> bool {
        self.tags.contains_key(&tag)
    }

    fn field(&self, tag: u16) -> Result<(u16, &'a [u8])> {
        let field = self
            .tags
            .get(&tag)
            .ok_or_else(|| invalid(format!("missing tag {tag}")))?;
        let kind = u16::from_le_bytes([field[0], field[1]]);
        let count = u32::from_le_bytes(field[2..6].try_into().unwrap()) as usize;
        let width = match kind {
            1 | 2 => 1,
            3 => 2,
            4 | 11 | 13 => 4,
            5 | 10 => 8,
            _ => return Err(invalid(format!("unsupported type for tag {tag}"))),
        };
        let size = count
            .checked_mul(width)
            .ok_or_else(|| invalid("field size overflow"))?;
        let bytes = if size <= 4 {
            &field[6..6 + size]
        } else {
            let start = u32::from_le_bytes(field[6..10].try_into().unwrap()) as usize;
            self.data
                .get(start..)
                .and_then(|b| b.get(..size))
                .ok_or_else(|| invalid(format!("tag {tag} is outside the file")))?
        };
        Ok((kind, bytes))
    }

    pub fn bytes(&self, tag: u16) -> Result<&'a [u8]> {
        match self.field(tag)? {
            (1 | 2, b) => Ok(b),
            _ => Err(invalid(format!("expected bytes for tag {tag}"))),
        }
    }

    pub fn integer(&self, tag: u16) -> Result<u32> {
        match self.field(tag)? {
            (3, [a, b]) => Ok(u16::from_le_bytes([*a, *b]) as u32),
            (4 | 13, [a, b, c, d]) => Ok(u32::from_le_bytes([*a, *b, *c, *d])),
            _ => Err(invalid(format!("expected one integer for tag {tag}"))),
        }
    }

    pub fn numbers<const N: usize>(&self, tag: u16) -> Result<[f64; N]> {
        let (kind, b) = self.field(tag)?;
        let stride = match kind {
            3 => 2,
            4 => 4,
            5 | 10 => 8,
            _ => return Err(invalid("unsupported numeric type")),
        };
        if b.len() != N * stride {
            return Err(invalid(format!("wrong count for tag {tag}")));
        }
        let mut result = [0.; N];
        for (slot, bytes) in result.iter_mut().zip(b.chunks_exact(stride)) {
            *slot = match kind {
                3 => u16::from_le_bytes(bytes.try_into().unwrap()) as f64,
                4 => u32::from_le_bytes(bytes.try_into().unwrap()) as f64,
                _ => {
                    let word = bytes[..4].try_into().unwrap();
                    let num = if kind == 5 {
                        u32::from_le_bytes(word) as f64
                    } else {
                        i32::from_le_bytes(word) as f64
                    };
                    let den = u32::from_le_bytes(bytes[4..].try_into().unwrap());
                    if den == 0 || (kind == 10 && den > i32::MAX as u32) {
                        return Err(invalid("invalid rational denominator"));
                    }
                    num / den as f64
                }
            };
        }
        Ok(result)
    }

    pub fn floats(&self, tag: u16, count: usize) -> Result<Vec<f32>> {
        let (kind, b) = self.field(tag)?;
        if kind != 11 || count.checked_mul(4) != Some(b.len()) {
            return Err(invalid(format!("wrong float array for tag {tag}")));
        }
        let values: Vec<_> = b
            .as_chunks::<4>()
            .0
            .iter()
            .map(|x| f32::from_le_bytes(*x))
            .collect();
        if values.iter().any(|v| !v.is_finite()) {
            return Err(invalid("non-finite DNG profile"));
        }
        Ok(values)
    }

    pub fn preview_strip(&self) -> Result<&'a [u8]> {
        let start = self.integer(273)? as usize;
        let length = self.integer(279)? as usize;
        self.data
            .get(start..)
            .and_then(|b| b.get(..length))
            .filter(|b| b.starts_with(&[255, 216]))
            .ok_or_else(|| invalid("invalid JPEG strip offset or length"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_is_bounded_by_the_declared_strip_not_by_jpeg_markers() {
        let mut data = b"II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, v) in [(273u16, 40u32), (279, 4)] {
            data.extend(tag.to_le_bytes());
            data.extend([4, 0, 1, 0, 0, 0]);
            data.extend(v.to_le_bytes());
        }
        data.extend([0, 0, 0, 0, 255, 216, 255, 216, 5, 6, 255, 217]);
        assert_eq!(
            Directory::root(&data).unwrap().preview_strip().unwrap(),
            [255, 216, 5, 6]
        );
        for n in 0..44 {
            assert!(Directory::root(&data[..n])
                .and_then(|d| d.preview_strip())
                .is_err())
        }
        data[30..34].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Directory::root(&data).unwrap().preview_strip().is_err());
        data[22..24].copy_from_slice(&273u16.to_le_bytes());
        assert!(Directory::root(&data).is_err());
    }
}
