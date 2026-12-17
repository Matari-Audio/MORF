#![forbid(unsafe_code)]
//! `morf-widgets`: Production studio audio & desktop widget kit.
//!
//! Includes `TextInput`, `ScrollView`, `CurveEditor`, `BinSpectrum`, `OklchColorPicker`, `SelectMenu`, and `kit`.

pub mod kit;
pub use kit::*;

use std::collections::VecDeque;
use std::ops::Range;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl_or_cmd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Secondary,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Backspace,
    Delete,
    Enter,
    Escape,
    Char(char),
}

pub trait Clipboard {
    fn get_text(&self) -> Option<String>;
    fn set_text(&mut self, text: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Delete,
    Other,
}

#[derive(Debug, Clone)]
struct UndoEntry {
    text: String,
    caret: usize,
    anchor: usize,
    kind: EditKind,
}

#[derive(Debug, Clone)]
pub struct UndoStack {
    undo: VecDeque<UndoEntry>,
    redo: Vec<UndoEntry>,
    max_entries: usize,
    coalesce_open: bool,
}

impl UndoStack {
    pub fn new(max_entries: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            max_entries: max_entries.max(1),
            coalesce_open: false,
        }
    }
    pub fn break_coalesce(&mut self) {
        self.coalesce_open = false;
    }
    pub fn record_before_edit(&mut self, text: &str, caret: usize, anchor: usize, kind: EditKind) {
        if kind == EditKind::Typing
            && self.coalesce_open
            && self.undo.back().is_some_and(|e| e.kind == EditKind::Typing)
        {
            self.redo.clear();
            return;
        }
        self.undo.push_back(UndoEntry {
            text: text.to_owned(),
            caret,
            anchor,
            kind,
        });
        while self.undo.len() > self.max_entries {
            self.undo.pop_front();
        }
        self.redo.clear();
        self.coalesce_open = kind == EditKind::Typing;
    }
    pub fn undo(
        &mut self,
        text: &str,
        caret: usize,
        anchor: usize,
    ) -> Option<(String, usize, usize)> {
        let e = self.undo.pop_back()?;
        self.redo.push(UndoEntry {
            text: text.to_owned(),
            caret,
            anchor,
            kind: EditKind::Other,
        });
        self.coalesce_open = false;
        Some((e.text, e.caret, e.anchor))
    }
    pub fn redo(
        &mut self,
        text: &str,
        caret: usize,
        anchor: usize,
    ) -> Option<(String, usize, usize)> {
        let e = self.redo.pop()?;
        self.undo.push_back(UndoEntry {
            text: text.to_owned(),
            caret,
            anchor,
            kind: EditKind::Other,
        });
        self.coalesce_open = false;
        Some((e.text, e.caret, e.anchor))
    }
}

#[derive(Debug, Clone)]
pub struct TextInput {
    text: String,
    pre_edit: String,
    caret: usize,
    anchor: usize,
    multiline: bool,
    submitted: bool,
    max_len: Option<usize>,
    scroll_x: f32,
    viewport_w: f32,
    char_w: f32,
    preedit: Option<String>,
    undo: UndoStack,
}

impl TextInput {
    pub fn with_text(text: impl Into<String>, multiline: bool, max_undo: usize) -> Self {
        let raw = text.into();
        let len = raw.len();
        let mut ti = Self {
            pre_edit: raw.clone(),
            text: raw,
            caret: len,
            anchor: len,
            multiline,
            submitted: false,
            max_len: None,
            scroll_x: 0.0,
            viewport_w: 160.0,
            char_w: 8.0,
            preedit: None,
            undo: UndoStack::new(max_undo),
        };
        ti.update_scroll();
        ti
    }
    pub fn with_max_len(mut self, max_len: Option<usize>) -> Self {
        self.max_len = max_len;
        self
    }
    pub fn set_max_len(&mut self, max_len: Option<usize>) {
        self.max_len = max_len;
    }
    pub fn max_len(&self) -> Option<usize> {
        self.max_len
    }
    pub fn with_viewport(mut self, viewport_w: f32, char_w: f32) -> Self {
        self.set_viewport(viewport_w, char_w);
        self
    }
    pub fn set_viewport(&mut self, viewport_w: f32, char_w: f32) {
        self.viewport_w = viewport_w.max(0.0);
        self.char_w = char_w.max(1.0);
        self.update_scroll();
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn caret(&self) -> usize {
        self.caret
    }
    pub fn submitted(&self) -> bool {
        self.submitted
    }
    pub fn scroll_x(&self) -> f32 {
        self.scroll_x
    }
    pub fn selection_range(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection_range()]
    }
    pub fn set_preedit(&mut self, p: Option<String>) {
        self.preedit = p.filter(|s| !s.is_empty());
    }

    fn update_scroll(&mut self) {
        if self.viewport_w <= 0.0 {
            self.scroll_x = 0.0;
            return;
        }
        let ls = self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1);
        let le = self.text[self.caret..]
            .find('\n')
            .map_or(self.text.len(), |i| self.caret + i);
        let cx = self.text[ls..self.caret].chars().count() as f32 * self.char_w;
        let lw = self.text[ls..le].chars().count() as f32 * self.char_w;
        if cx > self.scroll_x + self.viewport_w {
            self.scroll_x = cx - self.viewport_w;
        } else if cx < self.scroll_x {
            self.scroll_x = cx;
        }
        self.scroll_x = self.scroll_x.clamp(0.0, (lw - self.viewport_w).max(0.0));
    }

    fn sanitize(&self, s: &str) -> String {
        let norm = if self.multiline {
            s.replace("\r\n", "\n")
        } else {
            s.to_owned()
        };
        norm.chars()
            .filter(|&c| c != '\u{FFFD}' && ((self.multiline && c == '\n') || !c.is_control()))
            .collect()
    }

    fn move_caret(&mut self, pos: usize, shift: bool) -> bool {
        self.undo.break_coalesce();
        self.caret = pos;
        if !shift {
            self.anchor = pos;
        }
        self.update_scroll();
        true
    }

    fn delete_range(&mut self, r: Range<usize>) -> bool {
        self.undo
            .record_before_edit(&self.text, self.caret, self.anchor, EditKind::Delete);
        self.text.replace_range(r.clone(), "");
        self.caret = r.start;
        self.anchor = r.start;
        self.update_scroll();
        true
    }

    fn restore(&mut self, state: Option<(String, usize, usize)>) -> bool {
        state.is_some_and(|(t, c, a)| {
            self.text = t;
            self.caret = c;
            self.anchor = a;
            self.update_scroll();
            true
        })
    }

    pub fn insert_str(&mut self, s: &str, kind: EditKind) {
        let mut clean = self.sanitize(s);
        let r = self.selection_range();
        if let Some(limit) = self.max_len {
            let kept = self.text[..r.start].chars().count() + self.text[r.end..].chars().count();
            clean = clean.chars().take(limit.saturating_sub(kept)).collect();
        }
        if clean.is_empty() && (!s.is_empty() || r.is_empty()) {
            return;
        }
        self.undo
            .record_before_edit(&self.text, self.caret, self.anchor, kind);
        self.text.replace_range(r.clone(), &clean);
        self.caret = r.start + clean.len();
        self.anchor = self.caret;
        self.update_scroll();
    }

    pub fn handle_key(&mut self, key: Key, mods: Modifiers, cb: &mut dyn Clipboard) -> bool {
        self.submitted = false;
        if mods.ctrl_or_cmd {
            return match key {
                Key::Char('c' | 'C') => {
                    let s = self.selected_text();
                    !s.is_empty() && {
                        cb.set_text(s);
                        true
                    }
                }
                Key::Char('x' | 'X') => {
                    let r = self.selection_range();
                    !r.is_empty() && {
                        cb.set_text(&self.text[r.clone()]);
                        self.delete_range(r)
                    }
                }
                Key::Char('v' | 'V') => cb.get_text().is_some_and(|t| {
                    self.insert_str(&t, EditKind::Other);
                    true
                }),
                Key::Char('a' | 'A') => {
                    self.anchor = 0;
                    self.caret = self.text.len();
                    self.undo.break_coalesce();
                    self.update_scroll();
                    true
                }
                Key::Char('z' | 'Z') => {
                    let s = if mods.shift {
                        self.undo.redo(&self.text, self.caret, self.anchor)
                    } else {
                        self.undo.undo(&self.text, self.caret, self.anchor)
                    };
                    self.restore(s)
                }
                Key::Char('y' | 'Y') => {
                    let s = self.undo.redo(&self.text, self.caret, self.anchor);
                    self.restore(s)
                }
                Key::Enter => {
                    self.submitted = true;
                    self.pre_edit = self.text.clone();
                    self.undo.break_coalesce();
                    true
                }
                _ => false,
            };
        }
        match key {
            Key::Left => self.move_caret(
                self.text[..self.caret]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i),
                mods.shift,
            ),
            Key::Right => {
                let n = if self.caret < self.text.len() {
                    self.caret
                        + self.text[self.caret..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                } else {
                    self.caret
                };
                self.move_caret(n, mods.shift)
            }
            Key::Home => self.move_caret(
                self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1),
                mods.shift,
            ),
            Key::End => self.move_caret(
                self.text[self.caret..]
                    .find('\n')
                    .map_or(self.text.len(), |i| self.caret + i),
                mods.shift,
            ),
            Key::Backspace => {
                let r = self.selection_range();
                if !r.is_empty() {
                    self.delete_range(r)
                } else if self.caret == 0 {
                    false
                } else {
                    let prev = self.text[..self.caret]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(i, _)| i);
                    self.delete_range(prev..self.caret)
                }
            }
            Key::Delete => {
                let r = self.selection_range();
                if !r.is_empty() {
                    self.delete_range(r)
                } else if self.caret >= self.text.len() {
                    false
                } else {
                    let next = self.caret
                        + self.text[self.caret..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8);
                    self.delete_range(self.caret..next)
                }
            }
            Key::Enter => {
                if self.multiline {
                    self.insert_str("\n", EditKind::Typing);
                } else {
                    self.submitted = true;
                    self.pre_edit = self.text.clone();
                    self.undo.break_coalesce();
                }
                true
            }
            Key::Escape => {
                self.text = self.pre_edit.clone();
                self.caret = self.text.len();
                self.anchor = self.caret;
                self.preedit = None;
                self.undo.break_coalesce();
                self.update_scroll();
                true
            }
            Key::Char(c) if c != '\u{FFFD}' && !c.is_control() => {
                let mut b = [0u8; 4];
                self.insert_str(c.encode_utf8(&mut b), EditKind::Typing);
                true
            }
            _ => false,
        }
    }
}

/// Critically-damped momentum `ScrollView` with O(1) virtualized viewport culling.
#[derive(Debug, Clone)]
pub struct ScrollView {
    offset: f32,
    target: f32,
    velocity: f32,
    content_size: f32,
    viewport_size: f32,
}

impl ScrollView {
    pub fn new(content_size: f32, viewport_size: f32) -> Self {
        Self {
            offset: 0.0,
            target: 0.0,
            velocity: 0.0,
            content_size: content_size.max(0.0),
            viewport_size: viewport_size.max(0.0),
        }
    }
    pub fn max_scroll(&self) -> f32 {
        (self.content_size - self.viewport_size).max(0.0)
    }
    pub fn offset(&self) -> f32 {
        self.offset
    }
    pub fn scroll_by(&mut self, delta: f32) {
        self.target = (self.target + delta).clamp(0.0, self.max_scroll());
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if dt <= 0.0 {
            return false;
        }
        let (w, x0, v0) = (18.0f32, self.offset - self.target, self.velocity);
        let (exp, c) = ((-w * dt).exp(), v0 + w * x0);
        self.offset = (self.target + exp * (x0 + c * dt)).clamp(0.0, self.max_scroll());
        self.velocity = exp * (v0 - w * c * dt);
        if (self.offset - self.target).abs() < 1e-3 && self.velocity.abs() < 1e-3 {
            self.offset = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }

    pub fn visible_range(&self, item_height: f32, total_items: usize) -> Range<usize> {
        if total_items == 0 || item_height <= 0.0 {
            return 0..0;
        }
        let start = (self.offset / item_height).floor().max(0.0) as usize;
        let end = ((self.offset + self.viewport_size) / item_height)
            .ceil()
            .max(0.0) as usize;
        start.min(total_items)..end.min(total_items)
    }
}

/// Interactive piecewise cubic Bezier / ADSR / transfer-curve editor shared with DSP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knot {
    pub x: f32,
    pub y: f32,
    pub tension: f32,
}
impl Knot {
    pub fn new(x: f32, y: f32, tension: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            tension: tension.clamp(-1.0, 1.0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CurveEditor {
    knots: Vec<Knot>,
}

impl CurveEditor {
    pub fn new(mut knots: Vec<Knot>) -> Self {
        if knots.len() < 2 {
            knots = vec![Knot::new(0.0, 0.0, 0.0), Knot::new(1.0, 1.0, 0.0)];
        }
        knots.sort_by(|a, b| a.x.total_cmp(&b.x));
        knots[0].x = 0.0;
        if let Some(last) = knots.last_mut() {
            last.x = 1.0;
        }
        Self { knots }
    }

    pub fn knots(&self) -> &[Knot] {
        &self.knots
    }

    /// Exact allocation-free piecewise cubic evaluator shared between DSP and UI.
    pub fn evaluate(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        let seg = self
            .knots
            .partition_point(|k| k.x <= x)
            .saturating_sub(1)
            .min(self.knots.len() - 2);
        let (k0, k1) = (self.knots[seg], self.knots[seg + 1]);
        let t = ((x - k0.x) / (k1.x - k0.x).max(1e-6)).clamp(0.0, 1.0);
        let shaped = if k0.tension >= 0.0 {
            t.powf(1.0 / (1.0 + k0.tension * 3.0))
        } else {
            t.powf(1.0 - k0.tension * 3.0)
        };
        (k0.y + (k1.y - k0.y) * shaped).clamp(0.0, 1.0)
    }

    pub fn move_knot(&mut self, idx: usize, nx: f32, ny: f32, shift: bool, alt_lock_y: bool) {
        if idx >= self.knots.len() {
            return;
        }
        let (cur, scale, last) = (
            self.knots[idx],
            if shift { 0.1 } else { 1.0 },
            self.knots.len() - 1,
        );
        let (tx, ty) = (
            cur.x + (nx - cur.x) * scale,
            if alt_lock_y {
                cur.y
            } else {
                cur.y + (ny - cur.y) * scale
            },
        );
        self.knots[idx].x = if idx == 0 {
            0.0
        } else if idx == last {
            1.0
        } else {
            tx.clamp(self.knots[idx - 1].x + 1e-4, self.knots[idx + 1].x - 1e-4)
        };
        self.knots[idx].y = ty.clamp(0.0, 1.0);
    }
}

/// 1024-partial additive spectrum display & brush editor with pixel-column coalescing.
pub const NUM_BINS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreqScale {
    Linear,
    Log,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpectrumBar {
    pub bin_range: Range<usize>,
    pub amplitude: f32,
    pub peak: f32,
}

#[derive(Debug, Clone)]
pub struct BinSpectrum {
    pub bins: [f32; NUM_BINS],
    pub peaks: [f32; NUM_BINS],
    pub scale: FreqScale,
    last_bin: Option<usize>,
}

impl BinSpectrum {
    pub fn new(scale: FreqScale) -> Self {
        Self {
            bins: [0.0; NUM_BINS],
            peaks: [0.0; NUM_BINS],
            scale,
            last_bin: None,
        }
    }

    pub fn x_to_bin(&self, norm_x: f32) -> usize {
        let u = norm_x.clamp(0.0, 1.0);
        match self.scale {
            FreqScale::Linear => (u * (NUM_BINS - 1) as f32).round() as usize,
            FreqScale::Log => ((NUM_BINS as f32).powf(u) - 1.0).round().max(0.0) as usize,
        }
        .min(NUM_BINS - 1)
    }

    /// Continuous brush paint interpolating all bins between last and current pointer X.
    pub fn paint_to(&mut self, norm_x: f32, val: f32, button: PointerButton) {
        let cur = self.x_to_bin(norm_x);
        let target = if button == PointerButton::Secondary {
            0.0
        } else {
            val.clamp(0.0, 1.0)
        };
        let start = self.last_bin.unwrap_or(cur);
        for b in start.min(cur)..=start.max(cur) {
            self.bins[b] = target;
            self.peaks[b] = self.peaks[b].max(target);
        }
        self.last_bin = Some(cur);
    }

    pub fn end_paint(&mut self) {
        self.last_bin = None;
    }

    pub fn decay_peaks(&mut self, dt: f32) {
        let drop = (dt * 0.6).max(0.0);
        for i in 0..NUM_BINS {
            self.peaks[i] = (self.peaks[i] - drop).max(self.bins[i]);
        }
    }

    /// Coalesce 1024 partials into at most `width_px` max-pooled bars.
    pub fn coalesce_to_pixels(&self, width_px: usize) -> Vec<SpectrumBar> {
        let cols = width_px.clamp(1, NUM_BINS);
        (0..cols)
            .map(|c| {
                let b0 = (c * NUM_BINS) / cols;
                let b1 = (((c + 1) * NUM_BINS) / cols).max(b0 + 1).min(NUM_BINS);
                let (mut amp, mut pk) = (0.0f32, 0.0f32);
                for b in b0..b1 {
                    amp = amp.max(self.bins[b]);
                    pk = pk.max(self.peaks[b]);
                }
                SpectrumBar {
                    bin_range: b0..b1,
                    amplitude: amp,
                    peak: pk,
                }
            })
            .collect()
    }
}

/// Interactive OKLCH Color Picker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OklchColorPicker {
    pub l: f32,
    pub c: f32,
    pub h: f32,
}

impl OklchColorPicker {
    pub const fn new(l: f32, c: f32, h: f32) -> Self {
        Self { l, c, h }
    }
    pub fn drag_lc(&mut self, norm_l: f32, norm_c: f32) {
        self.l = norm_l.clamp(0.0, 1.0);
        self.c = norm_c.clamp(0.0, 1.0) * 0.37;
    }
    pub fn drag_hue(&mut self, norm_h: f32) {
        self.h = norm_h.rem_euclid(1.0) * 360.0;
    }
}

/// Keyboard-navigable escaping popover dropdown menu.
#[derive(Debug, Clone)]
pub struct SelectMenu {
    pub items: Vec<String>,
    pub selected: usize,
    pub highlighted: usize,
    pub open: bool,
}

impl SelectMenu {
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items,
            selected: 0,
            highlighted: 0,
            open: false,
        }
    }
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.highlighted = self.selected;
    }

    pub fn popover_rect(
        &self,
        anchor: Rect,
        item_h: f32,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Rect {
        let (vp_w, vp_h, row_h) = (viewport_w.max(0.0), viewport_h.max(0.0), item_h.max(1.0));
        let (w, h) = (
            anchor.w.max(140.0).min(vp_w),
            (self.items.len().max(1) as f32 * row_h)
                .min(240.0)
                .min(vp_h),
        );
        let x = anchor.x.clamp(0.0, (vp_w - w).max(0.0));
        let below = anchor.bottom() + 4.0;
        let y = (if below + h <= vp_h {
            below
        } else {
            anchor.y - h - 4.0
        })
        .clamp(0.0, (vp_h - h).max(0.0));
        Rect::new(x, y, w, h)
    }

    pub fn handle_key(&mut self, key: Key) -> bool {
        if !self.open || self.items.is_empty() {
            return false;
        }
        match key {
            Key::Down => {
                self.highlighted = (self.highlighted + 1) % self.items.len();
                true
            }
            Key::Up => {
                self.highlighted = (self.highlighted + self.items.len() - 1) % self.items.len();
                true
            }
            Key::Enter => {
                self.selected = self.highlighted;
                self.open = false;
                true
            }
            Key::Escape => {
                self.open = false;
                true
            }
            Key::Char(ch) => {
                let lc = ch.to_ascii_lowercase();
                self.items
                    .iter()
                    .position(|s| s.to_ascii_lowercase().starts_with(lc))
                    .is_some_and(|p| {
                        self.highlighted = p;
                        true
                    })
            }
            _ => false,
        }
    }
}
