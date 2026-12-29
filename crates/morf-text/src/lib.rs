#![forbid(unsafe_code)]

//! `morf-text`: visual BiDi reordering, Arabic joining, line wrapping with ellipsis,
//! subpixel glyph quantization, and LRU-bounded CPU glyph raster cache.

use std::collections::HashMap;

/// Returns `true` for strong RTL script code points (Hebrew & Arabic blocks).
#[inline]
fn is_rtl_char(ch: char) -> bool {
    matches!(ch as u32, 0x0590..=0x05FF | 0x0600..=0x065F | 0x066A..=0x06EF | 0x06FA..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Returns `true` for zero-width combining marks (Latin diacritics, Hebrew niqqud, Arabic harakat, ZWJ/VS).
#[inline]
fn is_zero_width_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 | 0x064B..=0x065F | 0x200B..=0x200D | 0xFE00..=0xFE0F)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BidiDir {
    Ltr,
    Rtl,
    Neutral,
}

fn reorder_bidi_line(line: &str, out: &mut String) {
    let mut clusters: Vec<&str> = Vec::new();
    let (mut start, mut started) = (0usize, false);
    for (idx, ch) in line.char_indices() {
        if started && !is_zero_width_mark(ch) {
            clusters.push(&line[start..idx]);
            start = idx;
        }
        started = true;
    }
    if started {
        clusters.push(&line[start..]);
    }
    if clusters.is_empty() {
        return;
    }
    let mut dirs: Vec<BidiDir> = (0..clusters.len())
        .map(|i| match clusters[i].chars().next() {
            Some(ch) if is_rtl_char(ch) => BidiDir::Rtl,
            Some(ch) if ch.is_alphabetic() || ch.is_numeric() => BidiDir::Ltr,
            Some('-' | '+' | '\u{2212}')
                if clusters
                    .get(i + 1)
                    .and_then(|n| n.chars().next())
                    .is_some_and(|n| n.is_numeric()) =>
            {
                BidiDir::Ltr
            }
            _ => BidiDir::Neutral,
        })
        .collect();
    let base = dirs
        .iter()
        .copied()
        .find(|&d| d != BidiDir::Neutral)
        .unwrap_or(BidiDir::Ltr);
    let mut i = 0;
    while i < dirs.len() {
        if dirs[i] != BidiDir::Neutral {
            i += 1;
            continue;
        }
        let prev = if i > 0 { dirs[i - 1] } else { base };
        let mut j = i + 1;
        while j < dirs.len() && dirs[j] == BidiDir::Neutral {
            j += 1;
        }
        let next = if j < dirs.len() { dirs[j] } else { base };
        dirs[i..j].fill(if prev == next { prev } else { base });
        i = j;
    }
    let mut runs: Vec<(BidiDir, usize, usize)> = Vec::new();
    let mut rstart = 0;
    for k in 1..=dirs.len() {
        if k == dirs.len() || dirs[k] != dirs[rstart] {
            runs.push((dirs[rstart], rstart, k));
            rstart = k;
        }
    }
    if base == BidiDir::Rtl {
        runs.reverse();
    }
    for (dir, s, e) in runs {
        if dir == BidiDir::Rtl {
            for c in clusters[s..e].iter().rev() {
                out.push_str(match *c {
                    "(" => ")",
                    ")" => "(",
                    "[" => "]",
                    "]" => "[",
                    "{" => "}",
                    "}" => "{",
                    "<" => ">",
                    ">" => "<",
                    _ => c,
                });
            }
        } else {
            for c in &clusters[s..e] {
                out.push_str(c);
            }
        }
    }
}

/// Whether `text` has a right-to-left character. Cheap for Latin text.
#[inline]
pub fn has_rtl(text: &str) -> bool {
    // Every such character starts with a UTF-8 byte of 0xD6 or more.
    text.bytes().any(|b| b >= 0xD6) && text.chars().any(is_rtl_char)
}

/// `text` as its glyphs go on screen from left to right: Arabic letters joined, right-to-left runs reversed.
pub fn visual_order(text: &str) -> String {
    reorder_bidi_visual(&join_arabic(text))
}

/// The first presentation form of an Arabic letter, and whether it also joins the letter after it.
/// The forms follow in the order isolated, final, initial, medial.
const fn arabic_forms(ch: char) -> Option<(u32, bool)> {
    let c = ch as u32;
    Some(match c {
        0x0622..=0x0625 => (0xFE81 + (c - 0x0622) * 2, false),
        0x0626 => (0xFE89, true),
        0x0627 => (0xFE8D, false),
        0x0628 => (0xFE8F, true),
        0x0629 => (0xFE93, false),
        0x062A..=0x062E => (0xFE95 + (c - 0x062A) * 4, true),
        0x062F..=0x0632 => (0xFEA9 + (c - 0x062F) * 2, false),
        0x0633..=0x063A => (0xFEB1 + (c - 0x0633) * 4, true),
        0x0641..=0x0647 => (0xFED1 + (c - 0x0641) * 4, true),
        0x0648..=0x0649 => (0xFEED + (c - 0x0648) * 2, false),
        0x064A => (0xFEF1, true),
        // Persian and Urdu.
        0x067E => (0xFB56, true),
        0x0686 => (0xFB7A, true),
        0x0698 => (0xFB8A, false),
        0x06A9 => (0xFB8E, true),
        0x06AF => (0xFB92, true),
        0x06CC => (0xFBFC, true),
        _ => return None,
    })
}

const TATWEEL: char = '\u{0640}';

/// Replaces Arabic letters by the form that joins their neighbours, and lam-alef by its ligature.
fn join_arabic(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let joins_next = |c: char| c == TATWEEL || arabic_forms(c).is_some_and(|(_, dual)| dual);
    let joins_prev = |c: char| c == TATWEEL || arabic_forms(c).is_some();
    let is_mark = |c: char| matches!(c as u32, 0x064B..=0x065F | 0x0670);
    let mut out = String::with_capacity(text.len());
    // The last letter that was not a mark.
    let mut prev = None::<char>;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        i += 1;
        if is_mark(ch) {
            out.push(ch);
            continue;
        }
        let after_joined = prev.is_some_and(joins_next);
        prev = Some(ch);
        let Some((first, _)) = arabic_forms(ch) else {
            out.push(ch);
            continue;
        };
        let ligature = match (ch, chars.get(i)) {
            ('\u{0644}', Some('\u{0622}')) => Some(0xFEF5),
            ('\u{0644}', Some('\u{0623}')) => Some(0xFEF7),
            ('\u{0644}', Some('\u{0625}')) => Some(0xFEF9),
            ('\u{0644}', Some('\u{0627}')) => Some(0xFEFB),
            _ => None,
        };
        let form = if let Some(lam_alef) = ligature {
            prev = Some(chars[i]);
            i += 1;
            lam_alef + u32::from(after_joined)
        } else {
            let before_joined = joins_next(ch)
                && chars[i..]
                    .iter()
                    .find(|&&c| !is_mark(c))
                    .is_some_and(|&c| joins_prev(c));
            first + u32::from(after_joined) + 2 * u32::from(before_joined)
        };
        out.push(char::from_u32(form).unwrap_or(ch));
    }
    out
}

/// Zero-dependency UAX #9-inspired visual BiDi reorderer preserving combining marks and LTR/digit runs.
pub fn reorder_bidi_visual(text: &str) -> String {
    if !text.chars().any(is_rtl_char) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for (idx, raw) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let (line, has_cr) = match raw.strip_suffix('\r') {
            Some(s) => (s, true),
            None => (raw, false),
        };
        reorder_bidi_line(line, &mut out);
        if has_cr {
            out.push('\r');
        }
    }
    out
}

fn truncate_line_with_ellipsis(
    line: &str,
    max_width: f32,
    measure: &impl Fn(&str) -> f32,
) -> String {
    let ell = "\u{2026}";
    if measure(ell) > max_width {
        return String::new();
    }
    let trimmed = line.trim_end();
    let mut buf = String::with_capacity(trimmed.len() + ell.len());
    buf.push_str(trimmed);
    buf.push_str(ell);
    if measure(&buf) <= max_width {
        return buf;
    }
    let mut end = trimmed.len();
    while end > 0 {
        end = trimmed[..end]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        buf.clear();
        buf.push_str(trimmed[..end].trim_end());
        buf.push_str(ell);
        if measure(&buf) <= max_width {
            return buf;
        }
    }
    ell.to_owned()
}

/// Wraps `text` into lines supporting `\n` hard breaks, word-boundary wrapping, and optional
/// `max_lines` ellipsis truncation on the final line.
pub fn wrap_lines(
    text: &str,
    max_width: f32,
    max_lines: Option<usize>,
    measure_str: impl Fn(&str) -> f32,
) -> Vec<String> {
    if max_lines == Some(0) {
        return Vec::new();
    }
    let limit = if max_width.is_finite() {
        let w = max_width.max(0.0);
        // Absorb IEEE-754 f32 non-associativity between layout measurement (`total * (sz / upem) * s`)
        // and scaled render re-wrap (`total * ((sz * s) / upem)`) without swallowing any real glyph.
        if w > 0.0 { w * (1.0 + 1e-4) } else { 0.0 }
    } else if max_width == f32::INFINITY {
        f32::INFINITY
    } else {
        0.0
    };
    let measure = |s: &str| {
        let w = measure_str(s);
        if w.is_finite() && w > 0.0 { w } else { 0.0 }
    };

    let mut lines: Vec<String> = Vec::new();
    for raw_para in text.split('\n') {
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        let mut words = para.split_whitespace().peekable();
        if words.peek().is_none() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in words {
            if !current.is_empty() {
                let mut candidate = String::with_capacity(current.len() + 1 + word.len());
                candidate.push_str(&current);
                candidate.push(' ');
                candidate.push_str(word);
                if measure(&candidate) <= limit {
                    current = candidate;
                    continue;
                }
                lines.push(std::mem::take(&mut current));
            }
            if measure(word) <= limit {
                current.push_str(word);
            } else {
                let mut chunk = String::new();
                for ch in word.chars() {
                    let mut next = String::with_capacity(chunk.len() + ch.len_utf8());
                    next.push_str(&chunk);
                    next.push(ch);
                    if !chunk.is_empty() && measure(&next) > limit {
                        lines.push(chunk);
                        chunk = String::from(ch);
                    } else {
                        chunk = next;
                    }
                }
                current = chunk;
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }

    if let Some(max) = max_lines
        && lines.len() > max
    {
        lines.truncate(max);
        if let Some(last) = lines.last_mut() {
            *last = truncate_line_with_ellipsis(last, limit, &measure);
        }
    }
    lines
}

pub const DEFAULT_RASTER_CACHE_ENTRIES: usize = 2048;

/// Key of one CPU glyph bitmap: font, glyph, size (1/16 px), variation axes and quarter-pixel phase
/// ([`quantize_subpixel_x`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RasterGlyphKey {
    pub face_hash: u64,
    pub gid: u16,
    pub px_q4: u16,
    pub axes_hash: u64,
    pub subpx_x: u8,
}

impl RasterGlyphKey {
    #[inline]
    #[must_use]
    pub fn new(face_hash: u64, gid: u16, px_size: f32, axes_hash: u64, subpx_x: u8) -> Self {
        let clamped = if px_size.is_finite() {
            px_size.clamp(0.0, 4095.0)
        } else {
            0.0
        };
        Self {
            face_hash,
            gid,
            px_q4: (clamped * 16.0).round() as u16,
            axes_hash,
            subpx_x: subpx_x & 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGlyph {
    pub width: usize,
    pub height: usize,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub alpha: Vec<u8>,
}

/// LRU-bounded CPU glyph rasterization cache keyed by `(face_hash, gid, px_q4, axes_hash)`.
#[derive(Debug)]
pub struct RasterGlyphCache {
    max_entries: usize,
    tick: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    entries: HashMap<RasterGlyphKey, (u64, CachedGlyph)>,
}

impl Default for RasterGlyphCache {
    fn default() -> Self {
        Self::new(DEFAULT_RASTER_CACHE_ENTRIES)
    }
}

impl RasterGlyphCache {
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: HashMap::with_capacity(max_entries.min(DEFAULT_RASTER_CACHE_ENTRIES)),
        }
    }

    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.tick = 0;
    }

    pub fn get(&mut self, key: RasterGlyphKey) -> Option<&CachedGlyph> {
        if !self.entries.contains_key(&key) {
            return None;
        }
        self.tick += 1;
        self.hits += 1;
        let entry = self.entries.get_mut(&key)?;
        entry.0 = self.tick;
        Some(&entry.1)
    }

    pub fn get_or_rasterize(
        &mut self,
        key: RasterGlyphKey,
        f: impl FnOnce() -> Option<CachedGlyph>,
    ) -> Option<&CachedGlyph> {
        if self.max_entries == 0 {
            return None;
        }
        if self.entries.contains_key(&key) {
            self.tick += 1;
            self.hits += 1;
            let entry = self.entries.get_mut(&key)?;
            entry.0 = self.tick;
            return Some(&entry.1);
        }
        self.misses += 1;
        let glyph = f()?;
        if self.entries.len() >= self.max_entries
            && let Some(&lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(k, _)| k)
        {
            self.entries.remove(&lru_key);
            self.evictions += 1;
        }
        self.tick += 1;
        self.entries.insert(key, (self.tick, glyph));
        self.entries.get(&key).map(|(_, g)| g)
    }
}

/// Quantizes a horizontal glyph pen position `x` into `(pixel_x, subpixel_phase)`.
///
/// Uses 4 subpixel phases (`0..4` representing `0.0, 0.25, 0.5, 0.75` px) when
/// `px_size <= 48.0`, and snaps to integer pixels (phase `0`) when `px_size > 48.0`.
#[inline]
#[must_use]
pub fn quantize_subpixel_x(x: f32, px_size: f32) -> (i32, u8) {
    if !x.is_finite() {
        return (0, 0);
    }
    if x >= i32::MAX as f32 {
        return (i32::MAX, 0);
    }
    if x <= i32::MIN as f32 {
        return (i32::MIN, 0);
    }
    if px_size.is_finite() && px_size > 48.0 {
        let px = x.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        return (px, 0);
    }
    let q = (f64::from(x) * 4.0).round() as i64;
    let px = q
        .div_euclid(4)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let phase = q.rem_euclid(4) as u8;
    (px, phase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_zero_width_mark() {
        assert!(!is_zero_width_mark('\u{05BE}'));
    }
}
