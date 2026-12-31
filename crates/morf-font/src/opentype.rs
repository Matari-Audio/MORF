//! OpenType `GSUB` (LookupType 1 Single, LookupType 4 Ligature, LookupType 6
//! Chaining Contextual, LookupType 7 Extension + `ScriptList`/`FeatureList`) and
//! `GPOS` LookupType 2 (Pair Positioning Format 1 & Format 2) layout tables.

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

const MAX_GSUB_DEPTH: u8 = 8;
const DEFAULT_GSUB_FEATURES: &[[u8; 4]] = &[*b"ccmp", *b"liga", *b"rlig", *b"calt", *b"rclt"];

#[derive(Debug, Clone)]
struct LigatureRule {
    lig_glyph: u16,
    components: Vec<u16>,
}

#[derive(Debug, Clone)]
enum SingleSubst {
    Delta {
        coverage: Coverage,
        delta: i16,
    },
    Array {
        coverage: Coverage,
        substitutes: Vec<u16>,
    },
}

impl SingleSubst {
    fn parse(data: &[u8], off: usize) -> Result<Self, FontError> {
        let fmt = u16_at(data, off)?;
        let cov_off = off
            .checked_add(usize::from(u16_at(
                data,
                off.checked_add(2).ok_or(FontError::UnexpectedEof)?,
            )?))
            .ok_or(FontError::UnexpectedEof)?;
        let coverage = Coverage::parse(data, cov_off)?;
        match fmt {
            1 => {
                let delta = i16_at(data, off.checked_add(4).ok_or(FontError::UnexpectedEof)?)?;
                Ok(Self::Delta { coverage, delta })
            }
            2 => {
                let count = usize::from(u16_at(
                    data,
                    off.checked_add(4).ok_or(FontError::UnexpectedEof)?,
                )?);
                let base = off.checked_add(6).ok_or(FontError::UnexpectedEof)?;
                if !count
                    .checked_mul(2)
                    .is_some_and(|n| n <= data.len().saturating_sub(base))
                {
                    return Err(FontError::UnexpectedEof);
                }
                let substitutes = (0..count)
                    .map(|i| u16_at(data, base + i * 2))
                    .collect::<Result<_, _>>()?;
                Ok(Self::Array {
                    coverage,
                    substitutes,
                })
            }
            _ => Err(FontError::MalformedTable("SingleSubst")),
        }
    }

    fn substitute(&self, gid: u16) -> Option<u16> {
        match self {
            Self::Delta { coverage, delta } => {
                coverage.get(gid).map(|_| gid.wrapping_add(*delta as u16))
            }
            Self::Array {
                coverage,
                substitutes,
            } => coverage
                .get(gid)
                .and_then(|idx| substitutes.get(idx).copied()),
        }
    }
}

#[derive(Debug, Clone)]
struct ChainRule {
    backtrack: Vec<u16>,
    input: Vec<u16>,
    lookahead: Vec<u16>,
    lookups: Vec<(u16, u16)>,
}

#[derive(Debug, Clone)]
enum ChainContextSubst {
    /// Format 1: glyph-ID-based rules indexed by first input glyph coverage index.
    Format1 {
        coverage: Coverage,
        rule_sets: Vec<Vec<ChainRule>>,
    },
    /// Format 2: class-based rules indexed by first input glyph class.
    Format2 {
        coverage: Coverage,
        backtrack_class: ClassDef,
        input_class: ClassDef,
        lookahead_class: ClassDef,
        rule_sets: Vec<Vec<ChainRule>>,
    },
    /// Format 3: coverage-array-based rule.
    Format3 {
        backtrack: Vec<Coverage>,
        input: Vec<Coverage>,
        lookahead: Vec<Coverage>,
        lookups: Vec<(u16, u16)>,
    },
}

fn read_u16_vec(data: &[u8], off: usize, count: usize) -> Result<(Vec<u16>, usize), FontError> {
    let bytes = count.checked_mul(2).ok_or(FontError::UnexpectedEof)?;
    let end = off.checked_add(bytes).ok_or(FontError::UnexpectedEof)?;
    if end > data.len() {
        return Err(FontError::UnexpectedEof);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(u16_at(data, off + i * 2)?);
    }
    Ok((out, end))
}

fn read_seq_lookups(
    data: &[u8],
    off: usize,
    count: usize,
) -> Result<(Vec<(u16, u16)>, usize), FontError> {
    let bytes = count.checked_mul(4).ok_or(FontError::UnexpectedEof)?;
    let end = off.checked_add(bytes).ok_or(FontError::UnexpectedEof)?;
    if end > data.len() {
        return Err(FontError::UnexpectedEof);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let b = off + i * 4;
        out.push((u16_at(data, b)?, u16_at(data, b + 2)?));
    }
    Ok((out, end))
}

fn parse_chain_rule(data: &[u8], off: usize) -> Result<ChainRule, FontError> {
    let bt_n = usize::from(u16_at(data, off)?);
    let (backtrack, pos) = read_u16_vec(data, off + 2, bt_n)?;
    let in_n = usize::from(u16_at(data, pos)?);
    let (input, pos) = read_u16_vec(data, pos + 2, in_n.saturating_sub(1))?;
    let la_n = usize::from(u16_at(data, pos)?);
    let (lookahead, pos) = read_u16_vec(data, pos + 2, la_n)?;
    let lk_n = usize::from(u16_at(data, pos)?);
    let (lookups, _) = read_seq_lookups(data, pos + 2, lk_n)?;
    Ok(ChainRule {
        backtrack,
        input,
        lookahead,
        lookups,
    })
}

fn parse_chain_rule_sets(
    data: &[u8],
    sub_off: usize,
    list_off: usize,
    set_count: usize,
) -> Result<Vec<Vec<ChainRule>>, FontError> {
    let (set_offs, _) = read_u16_vec(data, list_off, set_count)?;
    let mut sets = Vec::with_capacity(set_count);
    for rel in set_offs {
        if rel == 0 {
            sets.push(Vec::new());
            continue;
        }
        let rs_off = sub_off
            .checked_add(usize::from(rel))
            .ok_or(FontError::UnexpectedEof)?;
        let rule_count = usize::from(u16_at(data, rs_off)?);
        let (rule_offs, _) = read_u16_vec(data, rs_off + 2, rule_count)?;
        let mut rules = Vec::with_capacity(rule_count);
        for r_rel in rule_offs {
            let r_off = rs_off
                .checked_add(usize::from(r_rel))
                .ok_or(FontError::UnexpectedEof)?;
            rules.push(parse_chain_rule(data, r_off)?);
        }
        sets.push(rules);
    }
    Ok(sets)
}

impl ChainContextSubst {
    fn parse(data: &[u8], sub_off: usize) -> Result<Self, FontError> {
        let fmt = u16_at(data, sub_off)?;
        match fmt {
            1 => {
                let cov_off = sub_off
                    .checked_add(usize::from(u16_at(data, sub_off + 2)?))
                    .ok_or(FontError::UnexpectedEof)?;
                let coverage = Coverage::parse(data, cov_off)?;
                let set_count = usize::from(u16_at(data, sub_off + 4)?);
                let rule_sets = parse_chain_rule_sets(data, sub_off, sub_off + 6, set_count)?;
                Ok(Self::Format1 {
                    coverage,
                    rule_sets,
                })
            }
            2 => {
                let cov_off = sub_off
                    .checked_add(usize::from(u16_at(data, sub_off + 2)?))
                    .ok_or(FontError::UnexpectedEof)?;
                let parse_opt_class = |rel: u16| -> Result<ClassDef, FontError> {
                    if rel == 0 {
                        Ok(ClassDef::Format2(Vec::new()))
                    } else {
                        let off = sub_off
                            .checked_add(usize::from(rel))
                            .ok_or(FontError::UnexpectedEof)?;
                        ClassDef::parse(data, off)
                    }
                };
                let backtrack_class = parse_opt_class(u16_at(data, sub_off + 4)?)?;
                let input_class = parse_opt_class(u16_at(data, sub_off + 6)?)?;
                let lookahead_class = parse_opt_class(u16_at(data, sub_off + 8)?)?;
                let set_count = usize::from(u16_at(data, sub_off + 10)?);
                let rule_sets = parse_chain_rule_sets(data, sub_off, sub_off + 12, set_count)?;
                Ok(Self::Format2 {
                    coverage: Coverage::parse(data, cov_off)?,
                    backtrack_class,
                    input_class,
                    lookahead_class,
                    rule_sets,
                })
            }
            3 => {
                let bt_n = usize::from(u16_at(data, sub_off + 2)?);
                let (bt_offs, pos) = read_u16_vec(data, sub_off + 4, bt_n)?;
                let in_n = usize::from(u16_at(data, pos)?);
                let (in_offs, pos) = read_u16_vec(data, pos + 2, in_n)?;
                let la_n = usize::from(u16_at(data, pos)?);
                let (la_offs, pos) = read_u16_vec(data, pos + 2, la_n)?;
                let lk_n = usize::from(u16_at(data, pos)?);
                let (lookups, _) = read_seq_lookups(data, pos + 2, lk_n)?;
                let parse_covs = |offs: Vec<u16>| -> Result<Vec<Coverage>, FontError> {
                    offs.into_iter()
                        .map(|o| {
                            Coverage::parse(
                                data,
                                sub_off
                                    .checked_add(usize::from(o))
                                    .ok_or(FontError::UnexpectedEof)?,
                            )
                        })
                        .collect()
                };
                Ok(Self::Format3 {
                    backtrack: parse_covs(bt_offs)?,
                    input: parse_covs(in_offs)?,
                    lookahead: parse_covs(la_offs)?,
                    lookups,
                })
            }
            _ => Err(FontError::MalformedTable("ChainContextSubst")),
        }
    }

    /// Returns `(matched_input_len, sequence_lookups)` if this subtable matches at `pos`
    /// with its input span ending at or before `max_in_end`.
    fn match_at(
        &self,
        glyphs: &[u16],
        pos: usize,
        max_in_end: usize,
    ) -> Option<(usize, &[(u16, u16)])> {
        let gid = *glyphs.get(pos)?;
        let in_limit = max_in_end.min(glyphs.len());
        match self {
            Self::Format1 {
                coverage,
                rule_sets,
            } => {
                let set_idx = coverage.get(gid)?;
                let rules = rule_sets.get(set_idx)?;
                for r in rules {
                    let in_len = 1 + r.input.len();
                    if pos < r.backtrack.len()
                        || pos.saturating_add(in_len) > in_limit
                        || pos + in_len + r.lookahead.len() > glyphs.len()
                    {
                        continue;
                    }
                    if r.backtrack
                        .iter()
                        .enumerate()
                        .all(|(k, &g)| glyphs[pos - 1 - k] == g)
                        && r.input
                            .iter()
                            .enumerate()
                            .all(|(k, &g)| glyphs[pos + 1 + k] == g)
                        && r.lookahead
                            .iter()
                            .enumerate()
                            .all(|(k, &g)| glyphs[pos + in_len + k] == g)
                    {
                        return Some((in_len, &r.lookups));
                    }
                }
                None
            }
            Self::Format2 {
                coverage,
                backtrack_class,
                input_class,
                lookahead_class,
                rule_sets,
            } => {
                coverage.get(gid)?;
                let set_idx = usize::from(input_class.get(gid));
                let rules = rule_sets.get(set_idx)?;
                for r in rules {
                    let in_len = 1 + r.input.len();
                    if pos < r.backtrack.len()
                        || pos.saturating_add(in_len) > in_limit
                        || pos + in_len + r.lookahead.len() > glyphs.len()
                    {
                        continue;
                    }
                    if r.backtrack
                        .iter()
                        .enumerate()
                        .all(|(k, &cls)| backtrack_class.get(glyphs[pos - 1 - k]) == cls)
                        && r.input
                            .iter()
                            .enumerate()
                            .all(|(k, &cls)| input_class.get(glyphs[pos + 1 + k]) == cls)
                        && r.lookahead
                            .iter()
                            .enumerate()
                            .all(|(k, &cls)| lookahead_class.get(glyphs[pos + in_len + k]) == cls)
                    {
                        return Some((in_len, &r.lookups));
                    }
                }
                None
            }
            Self::Format3 {
                backtrack,
                input,
                lookahead,
                lookups,
            } => {
                let in_len = input.len();
                if in_len == 0
                    || pos < backtrack.len()
                    || pos.saturating_add(in_len) > in_limit
                    || pos + in_len + lookahead.len() > glyphs.len()
                {
                    return None;
                }
                let ok = backtrack
                    .iter()
                    .enumerate()
                    .all(|(k, c)| c.get(glyphs[pos - 1 - k]).is_some())
                    && input
                        .iter()
                        .enumerate()
                        .all(|(k, c)| c.get(glyphs[pos + k]).is_some())
                    && lookahead
                        .iter()
                        .enumerate()
                        .all(|(k, c)| c.get(glyphs[pos + in_len + k]).is_some());
                ok.then_some((in_len, lookups.as_slice()))
            }
        }
    }
}

#[derive(Debug, Clone)]
enum GsubLookup {
    Single(Vec<SingleSubst>),
    Ligature(Vec<(u16, Vec<LigatureRule>)>),
    ChainContext(Vec<ChainContextSubst>),
    Unsupported,
}

#[derive(Debug, Clone)]
struct FeatureEntry {
    tag: [u8; 4],
    lookups: Vec<u16>,
    required: bool,
}

/// Parsed OpenType `GSUB` substitution table (`ScriptList`, `FeatureList`, and
/// `LookupList` supporting LookupType 1 Single, LookupType 4 Ligature,
/// LookupType 6 Chaining Contextual, and LookupType 7 Extension).
#[derive(Debug, Clone, Default)]
pub struct GsubTable {
    lookups: Vec<GsubLookup>,
    features: Vec<FeatureEntry>,
    has_feature_list: bool,
    default_lookups: Vec<usize>,
}

fn tag_at(data: &[u8], off: usize) -> Result<[u8; 4], FontError> {
    let end = off.checked_add(4).ok_or(FontError::UnexpectedEof)?;
    let slice = data.get(off..end).ok_or(FontError::UnexpectedEof)?;
    Ok([slice[0], slice[1], slice[2], slice[3]])
}

fn resolve_script_lang_sys(data: &[u8], s_off: usize) -> Option<usize> {
    let default_ls = usize::from(u16_at(data, s_off).ok()?);
    if default_ls != 0 {
        return s_off.checked_add(default_ls);
    }
    let ls_count = usize::from(u16_at(data, s_off + 2).ok()?);
    for i in 0..ls_count {
        let rec = s_off.checked_add(4 + i * 6)?;
        let rel = usize::from(u16_at(data, rec + 4).ok()?);
        if rel != 0 {
            return s_off.checked_add(rel);
        }
    }
    None
}

fn parse_lang_sys_features(data: &[u8], sl_off: usize) -> Option<(Option<u16>, Vec<u16>)> {
    if sl_off == 0 {
        return None;
    }
    let script_count = usize::from(u16_at(data, sl_off).ok()?);
    let mut best_latn = None;
    let mut best_dflt = None;
    let mut first_valid = None;
    for i in 0..script_count {
        let rec = sl_off.checked_add(2 + i * 6)?;
        let tag = tag_at(data, rec).ok()?;
        let rel = usize::from(u16_at(data, rec + 4).ok()?);
        if rel == 0 {
            continue;
        }
        let s_off = sl_off.checked_add(rel)?;
        let Some(ls_off) = resolve_script_lang_sys(data, s_off) else {
            continue;
        };
        if first_valid.is_none() {
            first_valid = Some(ls_off);
        }
        if &tag == b"latn" {
            best_latn = Some(ls_off);
        } else if &tag == b"DFLT" {
            best_dflt = Some(ls_off);
        }
    }
    let ls_off = best_latn.or(best_dflt).or(first_valid)?;
    let req_idx = u16_at(data, ls_off + 2).ok()?;
    let feat_count = usize::from(u16_at(data, ls_off + 4).ok()?);
    let (indices, _) = read_u16_vec(data, ls_off + 6, feat_count).ok()?;
    Some(((req_idx != 0xFFFF).then_some(req_idx), indices))
}

fn parse_feature_list(
    data: &[u8],
    sl_off: usize,
    fl_off: usize,
) -> Result<(Vec<FeatureEntry>, bool), FontError> {
    if fl_off == 0 {
        return Ok((Vec::new(), false));
    }
    let feat_count = usize::from(u16_at(data, fl_off)?);
    if feat_count == 0 {
        return Ok((Vec::new(), false));
    }
    let (req_idx, allowed) = parse_lang_sys_features(data, sl_off)
        .unwrap_or_else(|| (None, (0..feat_count as u16).collect()));
    let mut entries = Vec::new();
    let mut push_feature = |fi: u16, required: bool| -> Result<(), FontError> {
        let idx = usize::from(fi);
        if idx >= feat_count {
            return Ok(());
        }
        let rec = fl_off
            .checked_add(2 + idx * 6)
            .ok_or(FontError::UnexpectedEof)?;
        let tag = tag_at(data, rec)?;
        let rel = usize::from(u16_at(data, rec + 4)?);
        if rel == 0 {
            return Ok(());
        }
        let f_off = fl_off.checked_add(rel).ok_or(FontError::UnexpectedEof)?;
        let lk_count = usize::from(u16_at(data, f_off + 2)?);
        let (lookups, _) = read_u16_vec(data, f_off + 4, lk_count)?;
        entries.push(FeatureEntry {
            tag,
            lookups,
            required,
        });
        Ok(())
    };
    if let Some(req) = req_idx {
        push_feature(req, true)?;
    }
    for fi in allowed {
        if Some(fi) != req_idx {
            push_feature(fi, false)?;
        }
    }
    Ok((entries, true))
}

impl GsubTable {
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 10 {
            return Err(FontError::UnexpectedEof);
        }
        let sl_off = usize::from(u16_at(data, 4)?);
        let fl_off = usize::from(u16_at(data, 6)?);
        let ll_off = usize::from(u16_at(data, 8)?);
        let (features, has_feature_list) = parse_feature_list(data, sl_off, fl_off)?;
        if ll_off == 0 {
            return Ok(Self {
                features,
                has_feature_list,
                lookups: Vec::new(),
                default_lookups: Vec::new(),
            });
        }
        let lookup_count = usize::from(u16_at(data, ll_off)?);
        let mut lookups = Vec::with_capacity(lookup_count);
        for i in 0..lookup_count {
            let l_rel = usize::from(u16_at(data, ll_off + 2 + i * 2)?);
            if l_rel == 0 {
                lookups.push(GsubLookup::Unsupported);
                continue;
            }
            let l_off = ll_off.checked_add(l_rel).ok_or(FontError::UnexpectedEof)?;
            let (l_type, sub_count) = (u16_at(data, l_off)?, usize::from(u16_at(data, l_off + 4)?));
            let mut single_subs = Vec::new();
            let mut lig_sets: Vec<(u16, Vec<LigatureRule>)> = Vec::new();
            let mut chain_subs = Vec::new();
            let mut resolved_type = 0u16;
            for s in 0..sub_count {
                let sub_rel = usize::from(u16_at(data, l_off + 6 + s * 2)?);
                if sub_rel == 0 {
                    continue;
                }
                let (mut sub_off, mut eff) = (
                    l_off.checked_add(sub_rel).ok_or(FontError::UnexpectedEof)?,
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
                match eff {
                    1 => {
                        resolved_type = 1;
                        single_subs.push(SingleSubst::parse(data, sub_off)?);
                    }
                    4 => {
                        if u16_at(data, sub_off)? != 1 {
                            continue;
                        }
                        resolved_type = 4;
                        let (cov, set_count) = (
                            Coverage::parse(
                                data,
                                sub_off + usize::from(u16_at(data, sub_off + 2)?),
                            )?,
                            usize::from(u16_at(data, sub_off + 4)?),
                        );
                        for (first_gid, cov_idx) in cov.iter_glyphs() {
                            if cov_idx >= set_count {
                                continue;
                            }
                            let ls_off =
                                sub_off + usize::from(u16_at(data, sub_off + 6 + cov_idx * 2)?);
                            let lig_count = usize::from(u16_at(data, ls_off)?);
                            if !lig_count
                                .checked_mul(2)
                                .is_some_and(|n| n <= data.len().saturating_sub(ls_off + 2))
                            {
                                return Err(FontError::UnexpectedEof);
                            }
                            let mut rules = Vec::with_capacity(lig_count);
                            for l in 0..lig_count {
                                let lig_off =
                                    ls_off + usize::from(u16_at(data, ls_off + 2 + l * 2)?);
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
                            if let Some((_, existing)) =
                                lig_sets.iter_mut().find(|(g, _)| *g == first_gid)
                            {
                                existing.extend(rules);
                            } else {
                                lig_sets.push((first_gid, rules));
                            }
                        }
                    }
                    6 => {
                        resolved_type = 6;
                        chain_subs.push(ChainContextSubst::parse(data, sub_off)?);
                    }
                    _ => {}
                }
            }
            let lookup = match resolved_type {
                1 if !single_subs.is_empty() => GsubLookup::Single(single_subs),
                4 if !lig_sets.is_empty() => {
                    for (_, rules) in &mut lig_sets {
                        rules.sort_by_key(|r| std::cmp::Reverse(r.components.len()));
                    }
                    lig_sets.sort_unstable_by_key(|(g, _)| *g);
                    GsubLookup::Ligature(lig_sets)
                }
                6 if !chain_subs.is_empty() => GsubLookup::ChainContext(chain_subs),
                _ => GsubLookup::Unsupported,
            };
            lookups.push(lookup);
        }
        let mut table = Self {
            lookups,
            features,
            has_feature_list,
            default_lookups: Vec::new(),
        };
        table.default_lookups = table.resolve_lookups(&[]);
        Ok(table)
    }

    fn resolve_lookups(&self, overrides: &[([u8; 4], bool)]) -> Vec<usize> {
        if !self.has_feature_list {
            return self
                .lookups
                .iter()
                .enumerate()
                .filter_map(|(i, lk)| matches!(lk, GsubLookup::Ligature(_)).then_some(i))
                .collect();
        }
        let mut active = Vec::new();
        for f in &self.features {
            let mut on = f.required || DEFAULT_GSUB_FEATURES.contains(&f.tag);
            for &(tag, enable) in overrides {
                if tag == f.tag {
                    on = enable;
                }
            }
            if on {
                for &idx in &f.lookups {
                    let i = usize::from(idx);
                    if i < self.lookups.len() && !matches!(self.lookups[i], GsubLookup::Unsupported)
                    {
                        active.push(i);
                    }
                }
            }
        }
        active.sort_unstable();
        active.dedup();
        active
    }

    /// Returns true if shaping with `features` has any active GSUB lookups.
    #[must_use]
    pub fn has_active_lookups(&self, features: &[([u8; 4], bool)]) -> bool {
        if features.is_empty() {
            !self.default_lookups.is_empty()
        } else {
            !self.resolve_lookups(features).is_empty()
        }
    }

    /// Applies default OpenType GSUB substitutions (`ccmp`, `liga`, `rlig`, `calt`, `rclt`).
    #[must_use]
    pub fn apply_ligatures(&self, glyphs: &[u16]) -> Vec<u16> {
        self.apply_features(glyphs, &[])
    }

    /// Applies OpenType GSUB substitutions with `features` overrides (in ascending `LookupList` order).
    #[must_use]
    pub fn apply_features(&self, glyphs: &[u16], features: &[([u8; 4], bool)]) -> Vec<u16> {
        if glyphs.is_empty() || self.lookups.is_empty() {
            return glyphs.to_vec();
        }
        let mut buf = glyphs.to_vec();
        if features.is_empty() {
            for &lk_idx in &self.default_lookups {
                self.apply_lookup(&mut buf, lk_idx, 0);
            }
        } else {
            for lk_idx in self.resolve_lookups(features) {
                self.apply_lookup(&mut buf, lk_idx, 0);
            }
        }
        buf
    }

    fn apply_lookup(&self, buf: &mut Vec<u16>, lk_idx: usize, depth: u8) {
        if depth >= MAX_GSUB_DEPTH || buf.is_empty() {
            return;
        }
        let Some(lookup) = self.lookups.get(lk_idx) else {
            return;
        };
        match lookup {
            GsubLookup::Single(subs) => {
                for gid in buf.iter_mut() {
                    for sub in subs {
                        if let Some(rep) = sub.substitute(*gid) {
                            *gid = rep;
                            break;
                        }
                    }
                }
            }
            GsubLookup::Ligature(sets) => {
                let mut i = 0;
                while i < buf.len() {
                    let gid = buf[i];
                    if let Ok(idx) = sets.binary_search_by_key(&gid, |(g, _)| *g) {
                        for rule in &sets[idx].1 {
                            if buf[i + 1..].starts_with(&rule.components) {
                                buf[i] = rule.lig_glyph;
                                buf.drain(i + 1..i + 1 + rule.components.len());
                                break;
                            }
                        }
                    }
                    i += 1;
                }
            }
            GsubLookup::ChainContext(subs) => {
                let mut i = 0;
                while i < buf.len() {
                    let mut matched_span = None;
                    for sub in subs {
                        if let Some((in_len, seq_lookups)) = sub.match_at(buf, i, buf.len()) {
                            // Matched rules (including `ignore sub` with 0 lookups) advance past
                            // the full matched input span, adjusted for nested length changes.
                            let mut span_end = i + in_len;
                            for &(seq_idx, nested_lk) in seq_lookups {
                                let target_pos = i + usize::from(seq_idx);
                                if target_pos >= span_end || target_pos >= buf.len() {
                                    continue;
                                }
                                let before_len = buf.len();
                                self.apply_lookup_at(
                                    buf,
                                    target_pos,
                                    span_end,
                                    usize::from(nested_lk),
                                    depth + 1,
                                );
                                let after_len = buf.len();
                                if after_len < before_len {
                                    span_end = span_end.saturating_sub(before_len - after_len);
                                } else if after_len > before_len {
                                    span_end = span_end.saturating_add(after_len - before_len);
                                }
                            }
                            matched_span = Some(span_end.saturating_sub(i).max(1));
                            break;
                        }
                    }
                    i += matched_span.unwrap_or(1);
                }
            }
            GsubLookup::Unsupported => {}
        }
    }

    fn apply_lookup_at(
        &self,
        buf: &mut Vec<u16>,
        pos: usize,
        limit: usize,
        lk_idx: usize,
        depth: u8,
    ) {
        if depth >= MAX_GSUB_DEPTH || pos >= buf.len() || pos >= limit {
            return;
        }
        let Some(lookup) = self.lookups.get(lk_idx) else {
            return;
        };
        match lookup {
            GsubLookup::Single(subs) => {
                let gid = buf[pos];
                for sub in subs {
                    if let Some(rep) = sub.substitute(gid) {
                        buf[pos] = rep;
                        break;
                    }
                }
            }
            GsubLookup::Ligature(sets) => {
                let gid = buf[pos];
                let end = limit.min(buf.len());
                if let Ok(idx) = sets.binary_search_by_key(&gid, |(g, _)| *g) {
                    for rule in &sets[idx].1 {
                        if buf[pos + 1..end].starts_with(&rule.components) {
                            buf[pos] = rule.lig_glyph;
                            buf.drain(pos + 1..pos + 1 + rule.components.len());
                            break;
                        }
                    }
                }
            }
            GsubLookup::ChainContext(subs) => {
                let end_limit = limit.min(buf.len());
                for sub in subs {
                    if let Some((in_len, seq_lookups)) = sub.match_at(buf, pos, end_limit) {
                        let mut span_end = pos + in_len;
                        for &(seq_idx, nested_lk) in seq_lookups {
                            let target_pos = pos + usize::from(seq_idx);
                            if target_pos >= span_end || target_pos >= buf.len() {
                                continue;
                            }
                            let before_len = buf.len();
                            self.apply_lookup_at(
                                buf,
                                target_pos,
                                span_end,
                                usize::from(nested_lk),
                                depth + 1,
                            );
                            let after_len = buf.len();
                            if after_len < before_len {
                                span_end = span_end.saturating_sub(before_len - after_len);
                            } else if after_len > before_len {
                                span_end = span_end.saturating_add(after_len - before_len);
                            }
                        }
                        break;
                    }
                }
            }
            GsubLookup::Unsupported => {}
        }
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
