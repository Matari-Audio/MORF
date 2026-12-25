#![forbid(unsafe_code)]

//! `morf-text`: Unicode/CJK/NBSP line breaking, caret & selection hit testing,
//! `ImePreedit`, zero-layout `[u8; 64]` `LiveReadout`, and bounded-memory LRU `GlyphAtlas`.

use std::collections::HashMap;

const NBSP: char = '\u{00A0}';
const NARROW_NBSP: char = '\u{202F}';
const WORD_JOINER: char = '\u{2060}';

#[derive(Debug, Clone, PartialEq)]
pub struct LineSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub width: f32,
    pub hard_break: bool,
}

#[inline]
fn is_breakable_space(c: char) -> bool {
    matches!(c, ' ' | '\t')
}

#[inline]
fn is_non_breaking(c: char) -> bool {
    matches!(c, NBSP | NARROW_NBSP | WORD_JOINER)
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xFF00..=0xFFEF
    )
}

fn measure_str<F: FnMut(char) -> f32>(s: &str, advance_fn: &mut F) -> f32 {
    s.chars().map(|ch| advance_fn(ch).max(0.0)).sum()
}

/// Unicode-aware line breaker handling ASCII words, hard newlines, NBSP, CJK, and over-wide fallback.
pub fn break_lines<F: FnMut(char) -> f32>(
    text: &str,
    max_width: f32,
    mut advance_fn: F,
) -> Vec<LineSpan> {
    let limit = max_width.max(0.0);
    let mut out = Vec::new();
    let mut offset = 0usize;

    for raw_para in text.split('\n') {
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        let para_start = offset;
        let hard_break = offset + raw_para.len() < text.len();
        offset += raw_para.len() + usize::from(hard_break);

        // Tokenize into clusters (gluing NBSP) and breakable spaces.
        let mut tokens: Vec<(usize, usize, f32, bool)> = Vec::new();
        let mut iter = para.char_indices().peekable();
        while let Some((rel, ch)) = iter.next() {
            let abs = para_start + rel;
            if is_breakable_space(ch) {
                let mut end = abs + ch.len_utf8();
                let mut w = advance_fn(ch).max(0.0);
                while let Some(&(nr, nc)) = iter.peek() {
                    if !is_breakable_space(nc) {
                        break;
                    }
                    iter.next();
                    end = para_start + nr + nc.len_utf8();
                    w += advance_fn(nc).max(0.0);
                }
                tokens.push((abs, end, w, true));
            } else if is_cjk(ch) {
                tokens.push((abs, abs + ch.len_utf8(), advance_fn(ch).max(0.0), false));
            } else {
                let mut end = abs + ch.len_utf8();
                let mut w = advance_fn(ch).max(0.0);
                let mut prev = ch;
                while let Some(&(nr, nc)) = iter.peek() {
                    if is_breakable_space(nc) || (is_cjk(nc) && !is_non_breaking(prev)) {
                        break;
                    }
                    iter.next();
                    end = para_start + nr + nc.len_utf8();
                    w += advance_fn(nc).max(0.0);
                    prev = nc;
                }
                tokens.push((abs, end, w, false));
            }
        }

        let mut line_start = para_start;
        let mut line_end = para_start;
        let mut line_w = 0.0_f32;
        let mut has_content = false;
        let mut pending_space = 0.0_f32;

        for (ts, te, tw, is_sp) in tokens {
            if is_sp {
                if has_content {
                    pending_space += tw;
                }
                continue;
            }
            if has_content && line_w + pending_space + tw <= limit {
                line_end = te;
                line_w += pending_space + tw;
                pending_space = 0.0;
                continue;
            }
            if has_content {
                out.push(LineSpan {
                    byte_start: line_start,
                    byte_end: line_end,
                    width: line_w,
                    hard_break: false,
                });
                pending_space = 0.0;
            }
            if tw <= limit {
                line_start = ts;
                line_end = te;
                line_w = tw;
                has_content = true;
            } else {
                let mut cs = ts;
                let mut ce = ts;
                let mut cw = 0.0_f32;
                for (ri, ch) in text[ts..te].char_indices() {
                    let ai = ts + ri;
                    let aw = advance_fn(ch).max(0.0);
                    if ce > cs && cw + aw > limit {
                        out.push(LineSpan {
                            byte_start: cs,
                            byte_end: ce,
                            width: cw,
                            hard_break: false,
                        });
                        cs = ai;
                        cw = 0.0;
                    }
                    ce = ai + ch.len_utf8();
                    cw += aw;
                }
                line_start = cs;
                line_end = ce;
                line_w = cw;
                has_content = ce > cs;
            }
        }
        out.push(LineSpan {
            byte_start: line_start,
            byte_end: line_end,
            width: line_w,
            hard_break,
        });
    }
    out
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub fn caret_at_x<F: FnMut(char) -> f32>(line_text: &str, x: f32, mut advance_fn: F) -> usize {
    if x <= 0.0 {
        return 0;
    }
    let mut pen = 0.0_f32;
    for (byte_idx, ch) in line_text.char_indices() {
        let adv = advance_fn(ch).max(0.0);
        if x < pen + adv * 0.5 {
            return byte_idx;
        }
        pen += adv;
    }
    line_text.len()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionRect {
    pub line: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub fn selection_rects<F: FnMut(char) -> f32>(
    text: &str,
    lines: &[LineSpan],
    sel_start: usize,
    sel_end: usize,
    line_height: f32,
    mut advance_fn: F,
) -> Vec<SelectionRect> {
    let a = clamp_char_boundary(text, sel_start);
    let b = clamp_char_boundary(text, sel_end);
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    if start == end {
        return Vec::new();
    }
    let mut rects = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let ov0 = start.max(line.byte_start);
        let ov1 = end.min(line.byte_end);
        if ov0 < ov1 {
            let x = measure_str(&text[line.byte_start..ov0], &mut advance_fn);
            let width = measure_str(&text[ov0..ov1], &mut advance_fn);
            rects.push(SelectionRect {
                line: idx,
                x,
                y: idx as f32 * line_height,
                width,
                height: line_height,
            });
        }
    }
    rects
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImePreedit {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreeditRenderState {
    pub display_text: String,
    pub preedit_range: (usize, usize),
    pub preserved_selection: (usize, usize),
}

impl ImePreedit {
    pub fn render_state(&self, committed: &str, selection: (usize, usize)) -> PreeditRenderState {
        let a = clamp_char_boundary(committed, selection.0);
        let b = clamp_char_boundary(committed, selection.1);
        let (s0, s1) = if a <= b { (a, b) } else { (b, a) };
        let mut display_text = String::with_capacity(committed.len() + self.text.len());
        display_text.push_str(&committed[..s0]);
        let p0 = display_text.len();
        display_text.push_str(&self.text);
        let p1 = display_text.len();
        display_text.push_str(&committed[s1..]);
        PreeditRenderState {
            display_text,
            preedit_range: (p0, p1),
            preserved_selection: selection,
        }
    }
}

pub const LIVE_READOUT_CAP: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadoutAlign {
    Start,
    Center,
    End,
}

/// Zero-allocation `[u8; 64]` live readout for 60 Hz DAW values (`-88.8 dB`).
#[derive(Debug, Clone, Copy)]
pub struct LiveReadout {
    buf: [u8; LIVE_READOUT_CAP],
    len: u8,
    reserved_width: f32,
    text_width: f32,
    align: ReadoutAlign,
}

impl LiveReadout {
    pub const fn new(align: ReadoutAlign) -> Self {
        Self {
            buf: [0u8; LIVE_READOUT_CAP],
            len: 0,
            reserved_width: 0.0,
            text_width: 0.0,
            align,
        }
    }

    pub fn reserve<F: FnMut(char) -> f32>(&mut self, widest: &str, mut advance_fn: F) -> &mut Self {
        self.reserved_width = self
            .reserved_width
            .max(measure_str(widest, &mut advance_fn));
        self
    }

    pub fn set_text<F: FnMut(char) -> f32>(&mut self, text: &str, mut advance_fn: F) -> bool {
        let copy_len = clamp_char_boundary(text, LIVE_READOUT_CAP);
        let bytes = &text.as_bytes()[..copy_len];
        if self.len as usize == copy_len && &self.buf[..copy_len] == bytes {
            return false;
        }
        self.buf[..copy_len].copy_from_slice(bytes);
        self.len = copy_len as u8;
        self.text_width = measure_str(&text[..copy_len], &mut advance_fn);
        true
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }

    pub fn draw_offset_x(&self) -> f32 {
        let slack = (self.reserved_width - self.text_width).max(0.0);
        match self.align {
            ReadoutAlign::Start => 0.0,
            ReadoutAlign::Center => slack * 0.5,
            ReadoutAlign::End => slack,
        }
    }
}

const GLYPH_PAD: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub font_id: u32,
    pub glyph_id: u32,
    pub size_q6: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasRegion {
    pub page_id: u32,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Copy)]
struct Shelf {
    y: u16,
    height: u16,
    cursor_x: u16,
}

#[derive(Debug)]
struct AtlasPage {
    id: u32,
    width: u16,
    height: u16,
    pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    last_used: u64,
    keys: Vec<GlyphKey>,
}

impl AtlasPage {
    fn new(id: u32, width: u16, height: u16, bpp: u8, tick: u64) -> Self {
        Self {
            id,
            width,
            height,
            pixels: vec![0u8; width as usize * height as usize * bpp as usize],
            shelves: Vec::new(),
            last_used: tick,
            keys: Vec::new(),
        }
    }

    fn try_pack(&mut self, w: u16, h: u16) -> Option<(u16, u16)> {
        if w > self.width || h > self.height {
            return None;
        }
        let mut best: Option<(usize, u16)> = None;
        for (i, s) in self.shelves.iter().enumerate() {
            if s.height >= h
                && (s.cursor_x as usize + w as usize) <= self.width as usize
                && best.is_none_or(|(_, bh)| s.height < bh)
            {
                best = Some((i, s.height));
            }
        }
        if let Some((i, _)) = best {
            let s = &mut self.shelves[i];
            let pos = (s.cursor_x, s.y);
            s.cursor_x = s.cursor_x.saturating_add(w).saturating_add(GLYPH_PAD);
            return Some(pos);
        }
        let next_y = self.shelves.last().map_or(0, |s| {
            s.y.saturating_add(s.height).saturating_add(GLYPH_PAD)
        });
        if (next_y as usize + h as usize) <= self.height as usize {
            self.shelves.push(Shelf {
                y: next_y,
                height: h,
                cursor_x: w.saturating_add(GLYPH_PAD),
            });
            return Some((0, next_y));
        }
        None
    }
}

/// Bounded-memory 2D shelf-packed glyph atlas with strict `max_bytes` cap and LRU eviction.
#[derive(Debug)]
pub struct GlyphAtlas {
    page_w: u16,
    page_h: u16,
    bpp: u8,
    max_pages: usize,
    next_id: u32,
    tick: u64,
    pub evictions: u64,
    pages: Vec<AtlasPage>,
    entries: HashMap<GlyphKey, (usize, AtlasRegion)>,
}

impl GlyphAtlas {
    pub fn new(page_w: u16, page_h: u16, bpp: u8, max_bytes: usize) -> Self {
        let psize = page_w as usize * page_h as usize * bpp as usize;
        Self {
            page_w,
            page_h,
            bpp,
            max_pages: max_bytes.checked_div(psize).unwrap_or(0),
            next_id: 1,
            tick: 0,
            evictions: 0,
            pages: Vec::new(),
            entries: HashMap::new(),
        }
    }

    pub fn bytes_used(&self) -> usize {
        self.pages.iter().map(|p| p.pixels.len()).sum()
    }

    pub fn get(&mut self, key: GlyphKey) -> Option<AtlasRegion> {
        let &(pi, reg) = self.entries.get(&key)?;
        self.tick += 1;
        self.pages[pi].last_used = self.tick;
        Some(reg)
    }

    pub fn insert(&mut self, key: GlyphKey, w: u16, h: u16, bitmap: &[u8]) -> Option<AtlasRegion> {
        if let Some(r) = self.get(key) {
            return Some(r);
        }
        let expected = w as usize * h as usize * self.bpp as usize;
        if bitmap.len() != expected || w > self.page_w || h > self.page_h || self.max_pages == 0 {
            return None;
        }
        self.tick += 1;
        let now = self.tick;
        let (pi, x, y) = if let Some(found) = self
            .pages
            .iter_mut()
            .enumerate()
            .find_map(|(pi, page)| page.try_pack(w, h).map(|(x, y)| (pi, x, y)))
        {
            self.pages[found.0].last_used = now;
            found
        } else {
            let pi = if self.pages.len() < self.max_pages {
                let id = self.next_id;
                self.next_id += 1;
                self.pages
                    .push(AtlasPage::new(id, self.page_w, self.page_h, self.bpp, now));
                self.pages.len() - 1
            } else {
                let lru = self
                    .pages
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, p)| p.last_used)
                    .map(|(i, _)| i)?;
                for old_key in self.pages[lru].keys.drain(..) {
                    self.entries.remove(&old_key);
                }
                let id = self.next_id;
                self.next_id += 1;
                let p = &mut self.pages[lru];
                p.id = id;
                p.pixels.fill(0);
                p.shelves.clear();
                p.last_used = now;
                self.evictions += 1;
                lru
            };
            let (x, y) = self.pages[pi].try_pack(w, h)?;
            (pi, x, y)
        };
        let page = &mut self.pages[pi];
        let bpp = self.bpp as usize;
        let row_bytes = w as usize * bpp;
        let stride = self.page_w as usize * bpp;
        for row in 0..h as usize {
            let dst_off = (y as usize + row) * stride + x as usize * bpp;
            let src_off = row * row_bytes;
            page.pixels[dst_off..dst_off + row_bytes]
                .copy_from_slice(&bitmap[src_off..src_off + row_bytes]);
        }
        page.keys.push(key);
        let reg = AtlasRegion {
            page_id: page.id,
            x,
            y,
            width: w,
            height: h,
        };
        self.entries.insert(key, (pi, reg));
        Some(reg)
    }
}

/// Returns `true` for strong RTL script code points (Hebrew & Arabic blocks).
#[inline]
pub fn is_rtl_char(ch: char) -> bool {
    matches!(ch as u32, 0x0590..=0x05FF | 0x0600..=0x065F | 0x066A..=0x06EF | 0x06FA..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Returns `true` for zero-width combining marks (Latin diacritics, Hebrew niqqud, Arabic harakat, ZWJ/VS).
#[inline]
pub fn is_zero_width_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 | 0x064B..=0x065F | 0x200B..=0x200D | 0xFE00..=0xFE0F)
}

#[inline]
fn is_wide_or_emoji(ch: char) -> bool {
    is_cjk(ch)
        || matches!(ch as u32, 0x3000..=0x303F | 0x2600..=0x27BF | 0x1F300..=0x1FAFF | 0x20000..=0x2FA1F)
}

/// Character-cluster advance width in logical pixels (never UTF-8 byte length).
pub fn measure_text_advance_px(text: &str, font_px: f32) -> f32 {
    let px = font_px.max(0.0);
    text.split('\n')
        .map(|l| {
            l.strip_suffix('\r')
                .unwrap_or(l)
                .chars()
                .map(|ch| {
                    if is_zero_width_mark(ch) {
                        0.0
                    } else if is_wide_or_emoji(ch) {
                        px
                    } else {
                        px * 0.56
                    }
                })
                .sum::<f32>()
        })
        .fold(0.0_f32, f32::max)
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

/// Truncates `text` on a char boundary and appends `'…'` (`\u{2026}`) so the result fits
/// within `max_width`, or returns `text` unchanged if it already fits.
pub fn truncate_ellipsis(text: &str, max_width: f32, measure_char: impl Fn(char) -> f32) -> String {
    if text.is_empty() {
        return String::new();
    }
    if max_width.is_nan() || max_width < 0.0 {
        return String::new();
    }
    let char_w = |ch: char| {
        let w = measure_char(ch);
        if w.is_finite() && w > 0.0 { w } else { 0.0 }
    };
    let total: f32 = text.chars().map(char_w).sum();
    if total <= max_width {
        return text.to_owned();
    }
    let ell_w = char_w('\u{2026}');
    if max_width < ell_w {
        return String::new();
    }
    let budget = max_width - ell_w;
    let mut acc = 0.0_f32;
    let mut cut = 0usize;
    for (idx, ch) in text.char_indices() {
        let w = char_w(ch);
        if acc + w <= budget {
            acc += w;
            cut = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let mut out = String::with_capacity(cut + '\u{2026}'.len_utf8());
    out.push_str(&text[..cut]);
    out.push('\u{2026}');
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
