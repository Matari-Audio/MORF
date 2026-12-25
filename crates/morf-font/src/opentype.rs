//! OpenType `GSUB` LookupType 4 (Ligature Substitution) and `GPOS` LookupType 2
//! (Pair Positioning Format 1 & Format 2) layout tables.

#![forbid(unsafe_code)]

use crate::{FontError, i16_at, u16_at, u32_at};

const MAX_COVERAGE_GLYPHS: usize = 65_536;

/// A shaped glyph produced by [`crate::FontFace::shape_text`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapedGlyph {
    pub glyph_id: u16,
    pub x_offset: f32,
    pub x_advance: f32,
}

#[derive(Debug, Clone)]
enum Coverage {
    Format1(Vec<u16>),
    Format2(Vec<(u16, u16, u16)>),
}

impl Coverage {
    fn parse(data: &[u8], off: usize) -> Result<Self, FontError> {
        let (fmt, count) = (
            u16_at(data, off)?,
            usize::from(u16_at(
                data,
                off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
            )?),
        );
        let base = off.checked_add(4).ok_or(FontError::UnexpectedEof)?;
        let rem = data.len().saturating_sub(base);
        match fmt {
            1 => {
                if !count.checked_mul(2).is_some_and(|n| n <= rem) {
                    return Err(FontError::UnexpectedEof);
                }
                Ok(Self::Format1(
                    (0..count)
                        .map(|i| u16_at(data, base + i * 2))
                        .collect::<Result<_, _>>()?,
                ))
            }
            2 => {
                if !count.checked_mul(6).is_some_and(|n| n <= rem) {
                    return Err(FontError::UnexpectedEof);
                }
                Ok(Self::Format2(
                    (0..count)
                        .map(|i| {
                            let b = base + i * 6;
                            Ok((u16_at(data, b)?, u16_at(data, b + 2)?, u16_at(data, b + 4)?))
                        })
                        .collect::<Result<_, _>>()?,
                ))
            }
            _ => Err(FontError::MalformedTable("Coverage")),
        }
    }

    fn get(&self, gid: u16) -> Option<usize> {
        match self {
            Self::Format1(g) => g.binary_search(&gid).ok(),
            Self::Format2(r) => {
                let &(s, e, sc) = r.get(r.partition_point(|&(_, end, _)| end < gid))?;
                (gid >= s && gid <= e).then(|| usize::from(sc) + usize::from(gid - s))
            }
        }
    }

    fn iter_glyphs(&self) -> Vec<(u16, usize)> {
        match self {
            Self::Format1(g) => g
                .iter()
                .enumerate()
                .take(MAX_COVERAGE_GLYPHS)
                .map(|(i, &gid)| (gid, i))
                .collect(),
            Self::Format2(r) => {
                let mut out = Vec::new();
                for &(s, e, sc) in r {
                    if s > e {
                        continue;
                    }
                    for g in s..=e {
                        if out.len() >= MAX_COVERAGE_GLYPHS {
                            return out;
                        }
                        out.push((g, usize::from(sc) + usize::from(g - s)));
                    }
                }
                out
            }
        }
    }
}

#[derive(Debug, Clone)]
enum ClassDef {
    Format1 { start: u16, classes: Vec<u16> },
    Format2(Vec<(u16, u16, u16)>),
}

impl ClassDef {
    fn parse(data: &[u8], off: usize) -> Result<Self, FontError> {
        match u16_at(data, off)? {
            1 => {
                let (start, count) = (
                    u16_at(data, off.checked_add(2).ok_or(FontError::UnexpectedEof)?)?,
                    usize::from(u16_at(
                        data,
                        off.checked_add(4).ok_or(FontError::UnexpectedEof)?,
                    )?),
                );
                let base = off.checked_add(6).ok_or(FontError::UnexpectedEof)?;
                if !count
                    .checked_mul(2)
                    .is_some_and(|n| n <= data.len().saturating_sub(base))
                {
                    return Err(FontError::UnexpectedEof);
                }
                Ok(Self::Format1 {
                    start,
                    classes: (0..count)
                        .map(|i| u16_at(data, base + i * 2))
                        .collect::<Result<_, _>>()?,
                })
            }
            2 => {
                let count = usize::from(u16_at(
                    data,
                    off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
                )?);
                let base = off.checked_add(4).ok_or(FontError::UnexpectedEof)?;
                if !count
                    .checked_mul(6)
                    .is_some_and(|n| n <= data.len().saturating_sub(base))
                {
                    return Err(FontError::UnexpectedEof);
                }
                Ok(Self::Format2(
                    (0..count)
                        .map(|i| {
                            let b = base + i * 6;
                            Ok((u16_at(data, b)?, u16_at(data, b + 2)?, u16_at(data, b + 4)?))
                        })
                        .collect::<Result<_, _>>()?,
                ))
            }
            _ => Err(FontError::MalformedTable("ClassDef")),
        }
    }

    fn get(&self, gid: u16) -> u16 {
        match self {
            Self::Format1 { start, classes } => gid
                .checked_sub(*start)
                .and_then(|i| classes.get(usize::from(i)).copied())
                .unwrap_or(0),
            Self::Format2(r) => r
                .get(r.partition_point(|&(_, end, _)| end < gid))
                .filter(|&&(s, e, _)| gid >= s && gid <= e)
                .map_or(0, |&(_, _, c)| c),
        }
    }
}

#[derive(Debug, Clone)]
struct LigatureRule {
    lig_glyph: u16,
    components: Vec<u16>,
}

/// Parsed OpenType `GSUB` ligature substitution rules (LookupType 4).
#[derive(Debug, Clone, Default)]
pub struct GsubTable {
    sets: Vec<(u16, Vec<LigatureRule>)>,
}

impl GsubTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 10 {
            return Err(FontError::UnexpectedEof);
        }
        let ll_off = usize::from(u16_at(data, 8)?);
        let (lookup_count, mut sets) = (
            usize::from(u16_at(data, ll_off)?),
            Vec::<(u16, Vec<LigatureRule>)>::new(),
        );
        for i in 0..lookup_count {
            let l_off = ll_off + usize::from(u16_at(data, ll_off + 2 + i * 2)?);
            let (l_type, sub_count) = (u16_at(data, l_off)?, usize::from(u16_at(data, l_off + 4)?));
            for s in 0..sub_count {
                let (mut sub_off, mut eff) = (
                    l_off + usize::from(u16_at(data, l_off + 6 + s * 2)?),
                    l_type,
                );
                if eff == 7 {
                    if u16_at(data, sub_off)? != 1 {
                        continue;
                    }
                    eff = u16_at(data, sub_off + 2)?;
                    sub_off = sub_off
                        .checked_add(u32_at(data, sub_off + 4)? as usize)
                        .ok_or(FontError::UnexpectedEof)?;
                }
                if eff != 4 || u16_at(data, sub_off)? != 1 {
                    continue;
                }
                let (cov, set_count) = (
                    Coverage::parse(data, sub_off + usize::from(u16_at(data, sub_off + 2)?))?,
                    usize::from(u16_at(data, sub_off + 4)?),
                );
                for (first_gid, cov_idx) in cov.iter_glyphs() {
                    if cov_idx >= set_count {
                        continue;
                    }
                    let ls_off = sub_off + usize::from(u16_at(data, sub_off + 6 + cov_idx * 2)?);
                    let lig_count = usize::from(u16_at(data, ls_off)?);
                    if !lig_count
                        .checked_mul(2)
                        .is_some_and(|n| n <= data.len().saturating_sub(ls_off + 2))
                    {
                        return Err(FontError::UnexpectedEof);
                    }
                    let mut rules = Vec::with_capacity(lig_count);
                    for l in 0..lig_count {
                        let lig_off = ls_off + usize::from(u16_at(data, ls_off + 2 + l * 2)?);
                        let (lig_glyph, comp_count) = (
                            u16_at(data, lig_off)?,
                            usize::from(u16_at(data, lig_off + 2)?),
                        );
                        if comp_count == 0 {
                            continue;
                        }
                        let comp_n = comp_count - 1;
                        if !comp_n
                            .checked_mul(2)
                            .is_some_and(|n| n <= data.len().saturating_sub(lig_off + 4))
                        {
                            return Err(FontError::UnexpectedEof);
                        }
                        let components = (0..comp_n)
                            .map(|c| u16_at(data, lig_off + 4 + c * 2))
                            .collect::<Result<_, _>>()?;
                        rules.push(LigatureRule {
                            lig_glyph,
                            components,
                        });
                    }
                    if let Some((_, existing)) = sets.iter_mut().find(|(g, _)| *g == first_gid) {
                        existing.extend(rules);
                    } else {
                        sets.push((first_gid, rules));
                    }
                }
            }
        }
        for (_, rules) in &mut sets {
            rules.sort_by_key(|r| std::cmp::Reverse(r.components.len()));
        }
        sets.sort_unstable_by_key(|(g, _)| *g);
        Ok(Self { sets })
    }

    #[must_use]
    pub fn apply_ligatures(&self, glyphs: &[u16]) -> Vec<u16> {
        if self.sets.is_empty() || glyphs.is_empty() {
            return glyphs.to_vec();
        }
        let (mut out, mut i) = (Vec::with_capacity(glyphs.len()), 0usize);
        while i < glyphs.len() {
            let (gid, mut matched) = (glyphs[i], false);
            if let Ok(idx) = self.sets.binary_search_by_key(&gid, |(g, _)| *g) {
                for rule in &self.sets[idx].1 {
                    if glyphs[i + 1..].starts_with(&rule.components) {
                        out.push(rule.lig_glyph);
                        i += 1 + rule.components.len();
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                out.push(gid);
                i += 1;
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
struct PairPosClassTable {
    coverage: Coverage,
    class_def1: ClassDef,
    class_def2: ClassDef,
    class1_count: usize,
    class2_count: usize,
    x_advances: Vec<i16>,
}

/// Parsed OpenType `GPOS` pair kerning table (LookupType 2, Formats 1 & 2).
#[derive(Debug, Clone, Default)]
pub struct GposTable {
    pairs: Vec<(u16, u16, i16)>,
    class_tables: Vec<PairPosClassTable>,
}

#[inline]
fn val_size(fmt: u16) -> usize {
    (fmt.count_ones() as usize) * 2
}
#[inline]
fn read_x_adv(data: &[u8], off: usize, fmt: u16) -> Result<i16, FontError> {
    if fmt & 0x0004 == 0 {
        Ok(0)
    } else {
        i16_at(data, off + ((fmt & 0x0003).count_ones() as usize) * 2)
    }
}

impl GposTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 10 {
            return Err(FontError::UnexpectedEof);
        }
        let ll_off = usize::from(u16_at(data, 8)?);
        let (lookup_count, mut pairs, mut class_tables) =
            (usize::from(u16_at(data, ll_off)?), Vec::new(), Vec::new());
        for i in 0..lookup_count {
            let l_off = ll_off + usize::from(u16_at(data, ll_off + 2 + i * 2)?);
            let (l_type, sub_count) = (u16_at(data, l_off)?, usize::from(u16_at(data, l_off + 4)?));
            for s in 0..sub_count {
                let (mut sub_off, mut eff) = (
                    l_off + usize::from(u16_at(data, l_off + 6 + s * 2)?),
                    l_type,
                );
                if eff == 9 {
                    if u16_at(data, sub_off)? != 1 {
                        continue;
                    }
                    eff = u16_at(data, sub_off + 2)?;
                    sub_off = sub_off
                        .checked_add(u32_at(data, sub_off + 4)? as usize)
                        .ok_or(FontError::UnexpectedEof)?;
                }
                if eff != 2 {
                    continue;
                }
                let (fmt, cov) = (
                    u16_at(data, sub_off)?,
                    Coverage::parse(data, sub_off + usize::from(u16_at(data, sub_off + 2)?))?,
                );
                let (vf1, vf2) = (u16_at(data, sub_off + 4)?, u16_at(data, sub_off + 6)?);
                let rec_sz = val_size(vf1) + val_size(vf2);
                if vf1 == 0 && vf2 == 0 {
                    continue;
                }
                if fmt == 1 {
                    let (set_count, pair_rec_sz) =
                        (usize::from(u16_at(data, sub_off + 8)?), 2 + rec_sz);
                    for (first_gid, cov_idx) in cov.iter_glyphs() {
                        if cov_idx >= set_count {
                            continue;
                        }
                        let ps_off =
                            sub_off + usize::from(u16_at(data, sub_off + 10 + cov_idx * 2)?);
                        let pv_count = usize::from(u16_at(data, ps_off)?);
                        if !pv_count
                            .checked_mul(pair_rec_sz)
                            .is_some_and(|n| n <= data.len().saturating_sub(ps_off + 2))
                        {
                            return Err(FontError::UnexpectedEof);
                        }
                        for p in 0..pv_count {
                            let ro = ps_off + 2 + p * pair_rec_sz;
                            pairs.push((
                                first_gid,
                                u16_at(data, ro)?,
                                read_x_adv(data, ro + 2, vf1)?,
                            ));
                        }
                    }
                } else if fmt == 2 {
                    let class_def1 =
                        ClassDef::parse(data, sub_off + usize::from(u16_at(data, sub_off + 8)?))?;
                    let class_def2 =
                        ClassDef::parse(data, sub_off + usize::from(u16_at(data, sub_off + 10)?))?;
                    let (class1_count, class2_count) = (
                        usize::from(u16_at(data, sub_off + 12)?),
                        usize::from(u16_at(data, sub_off + 14)?),
                    );
                    let mut cur = sub_off.checked_add(16).ok_or(FontError::UnexpectedEof)?;
                    let total = class1_count
                        .checked_mul(class2_count)
                        .ok_or(FontError::UnexpectedEof)?;
                    if !total
                        .checked_mul(rec_sz)
                        .is_some_and(|n| n <= data.len().saturating_sub(cur))
                    {
                        return Err(FontError::UnexpectedEof);
                    }
                    let mut x_advances = Vec::with_capacity(total);
                    for _ in 0..total {
                        x_advances.push(read_x_adv(data, cur, vf1)?);
                        cur += rec_sz;
                    }
                    class_tables.push(PairPosClassTable {
                        coverage: cov,
                        class_def1,
                        class_def2,
                        class1_count,
                        class2_count,
                        x_advances,
                    });
                }
            }
        }
        pairs.sort_by_key(|&(l, r, _)| (l, r));
        pairs.dedup_by_key(|p| (p.0, p.1));
        Ok(Self {
            pairs,
            class_tables,
        })
    }

    #[must_use]
    pub fn kerning(&self, left: u16, right: u16) -> Option<i16> {
        if let Ok(idx) = self
            .pairs
            .binary_search_by_key(&(left, right), |&(l, r, _)| (l, r))
        {
            return Some(self.pairs[idx].2);
        }
        for tbl in &self.class_tables {
            if tbl.coverage.get(left).is_some() {
                let (c1, c2) = (
                    usize::from(tbl.class_def1.get(left)),
                    usize::from(tbl.class_def2.get(right)),
                );
                if c1 < tbl.class1_count && c2 < tbl.class2_count {
                    let v = tbl.x_advances[c1 * tbl.class2_count + c2];
                    if v != 0 {
                        return Some(v);
                    }
                }
            }
        }
        None
    }
}
