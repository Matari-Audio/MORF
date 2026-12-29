//! OpenType pair kerning (`kern` Format 0).

#![forbid(unsafe_code)]

use crate::{FontError, i16_at as read_i16, u16_at as read_u16};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernPair {
    pub left: u16,
    pub right: u16,
    pub value: i16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KernTable {
    pairs: Vec<KernPair>,
}

impl KernTable {
    #[must_use]
    pub fn from_pairs(mut pairs: Vec<KernPair>) -> Self {
        pairs.sort_unstable_by_key(|p| (p.left, p.right));
        Self { pairs }
    }

    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 4 {
            return Err(FontError::UnexpectedEof);
        }
        if read_u16(data, 0)? != 0 {
            return Err(FontError::MalformedTable("kern"));
        }
        let (n_tables, mut off, mut pairs) = (usize::from(read_u16(data, 2)?), 4usize, Vec::new());
        for _ in 0..n_tables {
            if off + 6 > data.len() {
                return Err(FontError::UnexpectedEof);
            }
            let (len, cov) = (
                usize::from(read_u16(data, off + 2)?),
                read_u16(data, off + 4)?,
            );
            let end = off.checked_add(len).ok_or(FontError::UnexpectedEof)?;
            if len < 6 || end > data.len() {
                return Err(FontError::UnexpectedEof);
            }
            if (cov >> 8) == 0 && (cov & 0x0001) != 0 && (cov & 0x0006) == 0 {
                if len < 14 {
                    return Err(FontError::UnexpectedEof);
                }
                let n_pairs = usize::from(read_u16(data, off + 6)?);
                if n_pairs
                    .checked_mul(6)
                    .and_then(|b| 14usize.checked_add(b))
                    .is_none_or(|b| b > len)
                {
                    return Err(FontError::UnexpectedEof);
                }
                if (cov & 0x0008) != 0 {
                    pairs.clear();
                }
                let mut c = off + 14;
                for _ in 0..n_pairs {
                    pairs.push(KernPair {
                        left: read_u16(data, c)?,
                        right: read_u16(data, c + 2)?,
                        value: read_i16(data, c + 4)?,
                    });
                    c += 6;
                }
            }
            off = end;
        }
        pairs.sort_unstable_by_key(|p| (p.left, p.right));
        Ok(Self { pairs })
    }

    #[must_use]
    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        self.pairs
            .binary_search_by_key(&(left, right), |p| (p.left, p.right))
            .map_or(0, |i| self.pairs[i].value)
    }
    #[must_use]
    pub fn pairs(&self) -> &[KernPair] {
        &self.pairs
    }
}
