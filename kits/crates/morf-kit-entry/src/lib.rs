#![forbid(unsafe_code)]
//! `morf-kit-entry`: one-line text entry (caret, selection, word and line selection, undo,
//! clipboard, IME, secret and length cap), the field row around it, the 2D studio colour picker,
//! and the unified color swatch row with Hex/OKLCH popup picker.

mod color_parse;
mod color_picker;
mod color_swatch;
mod text_field;
pub use color_parse::{
    ColorFormat, format_color, format_hex, format_oklch, parse_color, parse_hex, parse_oklch,
};
pub use color_picker::{ColorPickerMode, color_picker, color_picker_oklch, color_picker_with_mode};
pub use color_swatch::{color_picker_popup, color_swatch, color_swatch_row};
pub use text_field::{Commit, TextField, text_field};

use morf::Ui;
use morf::geometry::Rect;
use morf::prelude::{A11y, Align, Color, Cursor, El, FINE_DRAG, Font, Ime, Key, Len, Mods, row};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{fill_at, outline, solid};
use morf_kit::{Face, Response, Side, Tokens, Tone, Type, Value, commit, icon, ink_text, snap};

/// What only an entry remembers between frames.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntryState {
    pub caret: usize,
    pub anchor: usize,
    pub scroll_x: f32,
    pub preedit: String,
    pub submitted: bool,
    initialized: bool,
    was_focused: bool,
    pre_edit: Option<String>,
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
}

impl EntryState {
    /// Reset selection and edit history so a freshly opened prompt selects all `len` bytes on frame 1.
    pub fn reset_selected(&mut self, len: usize) {
        self.anchor = 0;
        self.caret = len;
        self.scroll_x = 0.0;
        self.preedit.clear();
        self.submitted = false;
        self.initialized = true;
        self.was_focused = false;
        self.pre_edit = None;
        self.undo.clear();
        self.redo.clear();
    }
}

/// How an entry behaves and looks.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryOpts {
    pub secret: bool,
    pub max_len: Option<usize>,
    pub placeholder: String,
    pub face: Face,
    pub ty: Type,
    pub bare: bool,
}

impl Default for EntryOpts {
    fn default() -> Self {
        Self {
            secret: false,
            max_len: None,
            placeholder: String::new(),
            face: Face::Body,
            ty: Type::Label,
            bare: false,
        }
    }
}

const UNDO_DEPTH: usize = 64;
const DOT: &str = "•";

fn valid(c: char) -> bool {
    !c.is_control() && c != '\u{FFFD}'
}
fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn prev(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(i, _)| i)
}
fn clamp(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
fn prev_word(s: &str, mut i: usize) -> usize {
    for want in [false, true] {
        while i > 0 {
            let p = prev(s, i);
            if s[p..i].chars().next().is_some_and(|c| word(c) == want) {
                i = p;
            } else {
                break;
            }
        }
    }
    i
}
fn next_word(s: &str, mut i: usize) -> usize {
    for want in [false, true] {
        while i < s.len() {
            if let Some(c) = s[i..].chars().next()
                && word(c) == want
            {
                i += c.len_utf8();
            } else {
                break;
            }
        }
    }
    i
}
fn insert(dst: &mut String, caret: &mut usize, src: &str, max: Option<usize>) -> bool {
    let (mut any, mut n) = (false, dst.chars().count());
    for ch in src.chars().filter(|&c| valid(c)) {
        if max.is_some_and(|m| n >= m) {
            break;
        }
        dst.insert(*caret, ch);
        *caret += ch.len_utf8();
        n += 1;
        any = true;
    }
    any
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavUnit {
    Char,
    Word,
    Line,
}

fn arrow_nav(mods: Mods, is_macos: bool) -> NavUnit {
    if mods.meta {
        NavUnit::Line
    } else if mods.alt || (!is_macos && mods.ctrl) {
        NavUnit::Word
    } else {
        NavUnit::Char
    }
}

fn word_span(value: &str, idx: usize) -> (usize, usize) {
    if value.is_empty() {
        return (0, 0);
    }
    let idx = clamp(value, idx);
    let want_word = value[idx..]
        .chars()
        .next()
        .or_else(|| value[..idx].chars().next_back())
        .is_some_and(word);
    let (mut lo, mut hi) = (idx, idx);
    while lo > 0 {
        let p = prev(value, lo);
        if value[p..lo]
            .chars()
            .next()
            .is_some_and(|c| word(c) == want_word)
        {
            lo = p;
        } else {
            break;
        }
    }
    while hi < value.len() {
        if let Some(c) = value[hi..].chars().next()
            && word(c) == want_word
        {
            hi += c.len_utf8();
        } else {
            break;
        }
    }
    (lo, hi)
}

fn push_history(stack: &mut Vec<(String, usize, usize)>, v: &str, caret: usize, anchor: usize) {
    if stack.len() >= UNDO_DEPTH {
        stack.remove(0);
    }
    stack.push((v.to_owned(), caret, anchor));
}

fn push_undo(st: &mut EntryState, v: &str) {
    push_history(&mut st.undo, v, st.caret, st.anchor);
    st.redo.clear();
}

/// What the entry shows: dots for a secret value.
fn shown(value: &str, secret: bool) -> String {
    if secret {
        DOT.repeat(value.chars().count())
    } else {
        value.to_owned()
    }
}
/// The byte index in the shown text of byte `i` of `value`.
fn shown_at(value: &str, i: usize, secret: bool) -> usize {
    if secret {
        value[..clamp(value, i)].chars().count() * DOT.len()
    } else {
        clamp(value, i)
    }
}

/// Width of `s` at `px` in `font`.
fn width(font: Option<&Font>, s: &str, px: f32) -> f32 {
    font.map_or(s.chars().count() as f32 * px * 0.56, |f| {
        f.measure(s, px, &[]).w
    })
}

/// The byte index of the caret nearest `x` along `value`.
fn caret_at(font: Option<&Font>, value: &str, x: f32, px: f32, secret: bool) -> usize {
    let mut best = (0, f32::MAX);
    for (i, _) in value.char_indices().chain([(value.len(), ' ')]) {
        let d = (width(font, &shown(&value[..i], secret), px) - x).abs();
        if d < best.1 {
            best = (i, d);
        }
    }
    best.0
}

/// The byte index of the character containing `x` along `value` (or the last char past end).
fn char_at(font: Option<&Font>, value: &str, x: f32, px: f32, secret: bool) -> usize {
    let mut last = 0;
    for (i, ch) in value.char_indices() {
        last = i;
        let right = width(font, &shown(&value[..i + ch.len_utf8()], secret), px);
        if x < right {
            return i;
        }
    }
    last
}

/// A one-line entry for `value` with id `id`. `Response::changed` reports an edit this frame and
/// `Response::submitted` an Enter, which also gives up the focus; Escape restores the value it had
/// when it took the focus.
pub fn entry(ui: &mut Ui, t: &Tokens, id: &str, value: &mut String, opts: &EntryOpts) -> Response {
    let font = t.fonts.get(opts.face).or(ui.default_font()).cloned();
    let px = t.text.get(opts.ty);
    let pad = t.space.xs;
    let focused = ui.focused(id);
    let (rect, ptr, mods) = (ui.rect(id), ui.last_pointer(), ui.mods());
    // Escape also blurs in `begin_frame`, so it is read whether or not the entry still has focus.
    let escape = ui.keys().iter().any(|k| k.key == Key::Escape);
    let keys = if focused {
        ui.keys().to_vec()
    } else {
        Vec::new()
    };
    let typed = ui.take_text(id);
    let mut paste = if focused { ui.take_paste() } else { None };
    let clip_in = if focused { ui.clipboard_in() } else { None };
    let imes: Vec<Ime> = if focused {
        ui.ime().to_vec()
    } else {
        Vec::new()
    };
    let (pressed, dbl, tri) = (
        ui.edit(id) == Some(morf::Edit::Begin),
        ui.double_click(id),
        ui.triple_clicked(id),
    );
    let dragging = ui.active(id) && ui.last_buttons().primary && !pressed;
    let (mut changed, mut submitted, mut copy, mut ime_rect) = (false, false, None, None);
    let st = ui.local::<EntryState>(id);
    st.submitted = false;
    if st.was_focused && escape {
        if let Some(orig) = st.pre_edit.take()
            && *value != orig
        {
            *value = orig;
            changed = true;
        }
        (st.caret, st.anchor, st.was_focused) = (value.len(), value.len(), false);
        st.preedit.clear();
        st.undo.clear();
        st.redo.clear();
    }
    if focused {
        if !st.was_focused {
            (st.pre_edit, st.was_focused) = (Some(value.clone()), true);
        }
        if !st.initialized {
            (st.caret, st.anchor, st.initialized) = (value.len(), value.len(), true);
        }
    } else if st.was_focused {
        (st.pre_edit, st.was_focused) = (None, false);
    }
    (st.caret, st.anchor) = (clamp(value, st.caret), clamp(value, st.anchor));
    let local_x = |p: morf::Vec2, r: morf::Rect, scroll: f32| (p.x - r.x - pad + scroll).max(0.0);
    if tri && !value.is_empty() {
        (st.anchor, st.caret) = (0, value.len());
    } else if dbl && !value.is_empty() {
        let idx = match (ptr, rect) {
            (Some(p), Some(r)) => char_at(
                font.as_ref(),
                value,
                local_x(p, r, st.scroll_x),
                px,
                opts.secret,
            ),
            _ => st.caret,
        };
        (st.anchor, st.caret) = word_span(value, idx);
    } else if (pressed || dragging)
        && let (Some(p), Some(r)) = (ptr, rect)
    {
        st.caret = caret_at(
            font.as_ref(),
            value,
            local_x(p, r, st.scroll_x),
            px,
            opts.secret,
        );
        if pressed && !mods.shift {
            st.anchor = st.caret;
        }
    }
    if focused {
        for ime in &imes {
            match ime {
                Ime::Preedit(s) => st.preedit.clone_from(s),
                Ime::Commit(_) | Ime::Clear => st.preedit.clear(),
            }
        }
        let mut pasted = false;
        for k in &keys {
            let accel = k.mods.command();
            let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
            let cut = |st: &mut EntryState, v: &mut String| {
                v.drain(lo..hi);
                (st.caret, st.anchor) = (lo, lo);
            };
            match k.key {
                Key::Backspace | Key::Delete if lo < hi => {
                    push_undo(st, value);
                    cut(st, value);
                    changed = true;
                }
                Key::Backspace if st.caret > 0 => {
                    push_undo(st, value);
                    let p = if cfg!(target_os = "macos") && k.mods.meta {
                        0
                    } else if k.mods.ctrl || k.mods.alt {
                        prev_word(value, st.caret)
                    } else {
                        prev(value, st.caret)
                    };
                    value.drain(p..st.caret);
                    (st.caret, st.anchor, changed) = (p, p, true);
                }
                Key::Delete if st.caret < value.len() => {
                    push_undo(st, value);
                    let end = if cfg!(target_os = "macos") && k.mods.meta {
                        value.len()
                    } else if k.mods.ctrl || k.mods.alt {
                        next_word(value, st.caret)
                    } else {
                        st.caret + value[st.caret..].chars().next().map_or(0, char::len_utf8)
                    };
                    value.drain(st.caret..end);
                    (st.anchor, changed) = (st.caret, true);
                }
                Key::Left => {
                    st.caret = match arrow_nav(k.mods, cfg!(target_os = "macos")) {
                        NavUnit::Line => 0,
                        NavUnit::Word => prev_word(value, st.caret),
                        NavUnit::Char if !k.mods.shift && lo < hi => lo,
                        NavUnit::Char => prev(value, st.caret),
                    };
                    if !k.mods.shift {
                        st.anchor = st.caret;
                    }
                }
                Key::Right => {
                    st.caret = match arrow_nav(k.mods, cfg!(target_os = "macos")) {
                        NavUnit::Line => value.len(),
                        NavUnit::Word => next_word(value, st.caret),
                        NavUnit::Char if !k.mods.shift && lo < hi => hi,
                        NavUnit::Char => {
                            st.caret + value[st.caret..].chars().next().map_or(0, char::len_utf8)
                        }
                    };
                    if !k.mods.shift {
                        st.anchor = st.caret;
                    }
                }
                Key::Home => {
                    st.caret = 0;
                    if !k.mods.shift {
                        st.anchor = 0;
                    }
                }
                Key::End => {
                    st.caret = value.len();
                    if !k.mods.shift {
                        st.anchor = st.caret;
                    }
                }
                Key::Enter => {
                    (st.submitted, st.pre_edit, st.was_focused, submitted) =
                        (true, Some(value.clone()), false, true);
                }
                Key::Char('a' | 'A') if accel => {
                    (st.anchor, st.caret) = (0, value.len());
                }
                Key::Char('z' | 'Z') if accel && !k.mods.shift => {
                    if let Some((v, c, a)) = st.undo.pop() {
                        push_history(&mut st.redo, value, st.caret, st.anchor);
                        *value = v;
                        (st.caret, st.anchor, changed) = (clamp(value, c), clamp(value, a), true);
                    }
                }
                Key::Char('z' | 'Z') if accel && k.mods.shift => {
                    if let Some((v, c, a)) = st.redo.pop() {
                        push_history(&mut st.undo, value, st.caret, st.anchor);
                        *value = v;
                        (st.caret, st.anchor, changed) = (clamp(value, c), clamp(value, a), true);
                    }
                }
                Key::Char('y' | 'Y')
                    if !cfg!(target_os = "macos")
                        && k.mods.ctrl
                        && !k.mods.alt
                        && !k.mods.meta
                        && !k.mods.shift =>
                {
                    if let Some((v, c, a)) = st.redo.pop() {
                        push_history(&mut st.undo, value, st.caret, st.anchor);
                        *value = v;
                        (st.caret, st.anchor, changed) = (clamp(value, c), clamp(value, a), true);
                    }
                }
                Key::Char('x' | 'X') if accel && lo < hi => {
                    push_undo(st, value);
                    if !opts.secret {
                        copy = Some(value[lo..hi].to_owned());
                    }
                    cut(st, value);
                    changed = true;
                }
                Key::Char('c' | 'C') if accel && !opts.secret => {
                    copy = Some(if lo < hi {
                        value[lo..hi].to_owned()
                    } else {
                        value.clone()
                    });
                }
                Key::Char('v' | 'V') if accel => {
                    if let Some(p) = paste.take().or_else(|| clip_in.clone()) {
                        push_undo(st, value);
                        if lo < hi {
                            cut(st, value);
                            changed = true;
                        }
                        changed |= insert(value, &mut st.caret, &p, opts.max_len);
                        (st.anchor, pasted) = (st.caret, true);
                    }
                }
                _ => {}
            }
        }
        for text in [if pasted { None } else { paste.take() }, typed]
            .into_iter()
            .flatten()
        {
            let clean: String = text.chars().filter(|&c| valid(c)).collect();
            if clean.is_empty() {
                continue;
            }
            push_undo(st, value);
            let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
            if lo < hi {
                value.drain(lo..hi);
                st.caret = lo;
                changed = true;
            }
            changed |= insert(value, &mut st.caret, &clean, opts.max_len);
            st.anchor = st.caret;
        }
        let view = rect.map_or(f32::MAX, |r| (r.w - 2.0 * pad).max(1.0));
        let mut prefix = shown(&value[..st.caret], opts.secret);
        if !st.preedit.is_empty() {
            prefix.push_str(&shown(&st.preedit, opts.secret));
        }
        let cx = width(font.as_ref(), &prefix, px);
        if cx - st.scroll_x > view {
            st.scroll_x = cx - view;
        }
        if cx < st.scroll_x {
            st.scroll_x = cx;
        }
        st.scroll_x = st.scroll_x.max(0.0);
        if !submitted {
            let caret_w = t.stroke.regular.max(1.0);
            let box_h = rect.map_or(t.size.control, |r| r.h);
            let pad_x = rect.map_or(pad, |r| pad.min(r.w * 0.5));
            let pad_y = pad.min(box_h * 0.5);
            let inner_max_x = rect.map_or(f32::MAX, |r| (r.w - pad_x - caret_w).max(pad_x));
            let x = (pad_x + cx - st.scroll_x).clamp(pad_x, inner_max_x);
            let y = pad_y;
            let h = (box_h - 2.0 * pad_y).max(1.0);
            ime_rect = Some(morf::Rect {
                x,
                y,
                w: caret_w,
                h,
            });
        }
    }
    let view = EntryView {
        caret: st.caret,
        anchor: st.anchor,
        scroll_x: st.scroll_x,
        preedit: if st.preedit.is_empty() {
            String::new()
        } else {
            st.preedit.clone()
        },
    };
    if let Some(c) = copy {
        ui.set_clipboard(c);
    }
    if submitted {
        ui.blur();
    } else if let Some(r) = ime_rect {
        ui.set_ime_local_rect(id, r);
    }
    let caret = (focused && ui.caret_visible()).then_some(view.caret);
    let el = draw(t, value, &view, caret, focused, opts, font, px, pad);
    Response {
        changed,
        submitted,
        el: el
            .control(A11y::new(opts.placeholder.clone(), "textbox"))
            .cursor(Cursor::Text)
            .id(id),
    }
}

/// Lightweight per-frame display snapshot extracted from [`EntryState`] so `draw` never clones
/// undo/redo history buffers.
struct EntryView {
    caret: usize,
    anchor: usize,
    scroll_x: f32,
    preedit: String,
}

#[expect(clippy::too_many_arguments, reason = "one private paint step")]
fn draw(
    t: &Tokens,
    value: &str,
    st: &EntryView,
    caret: Option<usize>,
    focused: bool,
    opts: &EntryOpts,
    font: Option<Font>,
    px: f32,
    pad: f32,
) -> El {
    let placeholder = value.is_empty() && st.preedit.is_empty();
    let mut text = if placeholder {
        opts.placeholder.clone()
    } else {
        shown(value, opts.secret)
    };
    let ink = t.tone(if placeholder { Tone::Dim } else { Tone::Ink });
    let (accent, scroll) = (t.tone(Tone::Accent), st.scroll_x);
    let at = |i: usize| shown_at(value, i, opts.secret);
    let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
    let sel = (lo < hi && focused && st.preedit.is_empty()).then(|| {
        (
            width(font.as_ref(), &text[..at(lo)], px),
            width(font.as_ref(), &text[..at(hi)], px),
        )
    });
    let preedit_shown = if st.preedit.is_empty() {
        String::new()
    } else {
        shown(&st.preedit, opts.secret)
    };
    if !preedit_shown.is_empty() {
        text.insert_str(at(st.caret), &preedit_shown);
    }
    let caret_x = caret.map(|c| width(font.as_ref(), &text[..at(c) + preedit_shown.len()], px));
    let caret_w = t.stroke.regular;
    let opt2 =
        |k: CanvasKey, v: Option<(f32, f32)>| v.map_or(k.u64(0), |(a, b)| k.u64(1).f32(a).f32(b));
    let key = opt2(
        CanvasKey::new(0x656e_7472)
            .font(font.as_ref())
            .f32(px)
            .f32(pad)
            .f32(scroll)
            .str(&text)
            .color(ink)
            .color(accent),
        sel,
    );
    let key = opt2(key, caret_x.map(|x| (x, 0.0))).f32(caret_w).finish();
    let body = canvas_keyed(key, move |r| {
        let Some(font) = &font else { return vec![] };
        let x0 = r.x + pad - scroll;
        let mut out = Vec::new();
        let rect = |x: f32, w: f32, c: Color| {
            let mut p = Path::new();
            p.rect(Rect {
                x,
                y: r.y + pad,
                w,
                h: (r.h - 2.0 * pad).max(1.0),
            });
            Draw::fill(p, solid(c))
        };
        if let Some((a, b)) = sel {
            out.push(rect(x0 + a, (b - a).max(1.0), accent.with_alpha(0.35)));
        }
        if let Some(face) = font.face.as_deref()
            && let Some((path, _)) = outline(font, &text, px)
        {
            let s = px / f32::from(face.units_per_em.max(1));
            let (asc, desc) = (f32::from(face.ascent) * s, f32::from(face.descent) * s);
            out.push(fill_at(
                &path,
                x0,
                r.y + (r.h - (asc - desc)) / 2.0 + asc,
                ink,
            ));
        }
        if let Some(cx) = caret_x {
            out.push(rect(x0 + cx, caret_w, accent));
        }
        out
    })
    .grow(1.0)
    .h(Len::Fill);
    let el = row([body]).align(Align::Stretch).h(t.size.control).clip();
    if opts.bare {
        el
    } else {
        let fc = t.chrome.field;
        let el = el.radius(fc.radius).fill(t.tone(fc.fill));
        if focused {
            el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width)
        } else if let Some(b) = fc.border
            && fc.border_width > 0.0
        {
            el.stroke(t.tone(b), fc.border_width)
        } else {
            el
        }
    }
}

/// A field row: a leading icon, the body (an entry, a link) and a trailing action, in one box.
#[must_use]
pub fn field(t: &Tokens, lead: char, body: El, action: El) -> El {
    let fc = t.chrome.field;
    let el = row([
        icon(t, lead).tone(Tone::Dim).side(Side::Control).el(),
        body.grow(1.0),
        action,
    ])
    .align(Align::Center)
    .h(t.size.control)
    .radius(fc.radius)
    .fill(t.tone(fc.fill));
    match fc.border {
        Some(b) if fc.border_width > 0.0 => el.stroke(t.tone(b), fc.border_width),
        _ => el,
    }
}

#[derive(Debug, Default)]
struct ParamFieldState {
    editing: bool,
    fresh_click: bool,
    dirty: bool,
    buf: String,
    pressing: bool,
    dragging: bool,
    base: f64,
    raw_travel: f32,
    travel: f32,
    last: f64,
}

enum EnterEdit {
    SelectAll { fresh_click: bool },
    Seed(String),
}

const DRAG_THRESHOLD_PX: f32 = 2.5;
const SCRUB_EXTENT_PX: f32 = 120.0;

fn is_numeric_trigger(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ',')
}

fn clamp_scrub_travel(travel: f32, base: f64) -> f32 {
    if !travel.is_finite() {
        return 0.0;
    }
    let b = if base.is_finite() {
        base.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    travel.clamp(-b * SCRUB_EXTENT_PX, (1.0 - b) * SCRUB_EXTENT_PX)
}

fn param_readout<V: Value>(ui: &mut Ui, t: &Tokens, id: morf::Id, v: &V) -> El {
    let focus_ring = ui.focus_visible(id);
    let hovered = morf_kit::hover(ui, t, id);
    let fc = t.chrome.field;
    let fill = t.tone(fc.fill).mix(t.tone(fc.hover_fill), hovered);
    let (text, name) = (v.text(), v.label());
    let mut el = row([ink_text(
        t,
        text.clone(),
        Type::Label,
        Face::Mono,
        t.tone(fc.ink),
    )])
    .align(Align::Center)
    .h(t.size.control)
    .pad((t.space.s, 0.0))
    .radius(fc.radius)
    .fill(fill);
    if focus_ring {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), fc.border_width);
    }
    el.control(A11y::new(name, "slider").value(text))
        .cursor(Cursor::NsResize)
        .id(id)
}

/// Unified parameter numeric field:
/// - Vertical drag scrubs `v` smoothly (Shift for fine drag) in one bracketed host gesture, with
///   overshoot-clamped travel (zero dead-zone) and focus cleared on drag end so DAW shortcuts
///   (`Space`, `Ctrl/Cmd+Z`) stay unblocked.
/// - Double-click or `Alt`-click resets `v` to `v.default_norm()` in one bracketed host gesture.
/// - Single click, or pressing `Enter` or typing numeric triggers (`0..=9`, `-`, `+`, `.`, `,`)
///   while Tab-focused (`Ui::focus_visible`), enters inline text editing (`"textbox"` role).
/// - `Enter` or click-outside blur parses via `parse` and commits valid edits in one bracketed
///   gesture; `Escape` or unparseable input reverts without modifying `v`.
/// - Outside inline editing, the element exposes a non-text `"slider"` a11y role so
///   `Ui::focus_is_text()` remains `false`.
pub fn param_field<V: Value>(
    ui: &mut Ui,
    t: &Tokens,
    v: &mut V,
    parse: impl FnOnce(&str) -> Option<f64>,
) -> Response {
    let id = v.hit_id();
    let edit = ui.edit(id);
    let dbl = ui.double_click(id);
    let alt_reset = edit == Some(morf::Edit::Begin) && ui.mods().alt;
    let escape = ui.keys().iter().any(|k| k.key == Key::Escape);
    let (mut changed, mut submitted) = (false, false);

    let reset = (dbl || alt_reset) && {
        let st = ui.local::<ParamFieldState>(id);
        !st.editing || st.fresh_click
    };
    if reset {
        let st = ui.local::<ParamFieldState>(id);
        let was_dragging = st.dragging;
        *st = ParamFieldState::default();
        if was_dragging {
            v.end();
        }
        ui.blur();
        commit(v, v.default_norm());
        (changed, submitted) = (true, true);
    }

    if ui.local::<ParamFieldState>(id).editing {
        let mut buf = std::mem::take(&mut ui.local::<ParamFieldState>(id).buf);
        let opts = EntryOpts {
            face: Face::Mono,
            ty: Type::Label,
            ..EntryOpts::default()
        };
        let r = entry(ui, t, id.as_str(), &mut buf, &opts);
        let still_focused = ui.focused(id);
        let interacted =
            r.changed || !ui.keys().is_empty() || (!dbl && edit == Some(morf::Edit::Begin));
        let st = ui.local::<ParamFieldState>(id);
        if interacted {
            st.fresh_click = false;
        }
        if r.changed {
            st.dirty = true;
        }
        let should_commit = r.submitted || (!still_focused && !escape && st.dirty);
        if r.submitted || !still_focused {
            (st.editing, st.fresh_click, st.dirty) = (false, false, false);
            if should_commit && let Some(norm) = parse(buf.trim()) {
                commit(v, snap(norm, v.steps()));
                (changed, submitted) = (true, true);
            }
            return Response {
                changed,
                submitted,
                el: param_readout(ui, t, id, v),
            };
        }
        st.buf = buf;
        return Response {
            changed,
            submitted,
            el: r.el.a11y(A11y::new(v.label(), "textbox")),
        };
    }

    let (delta_y, shift, active, steps) = (
        ui.drag_delta_px(id).y,
        ui.mods().shift,
        ui.active(id),
        v.steps(),
    );
    let mut enter_edit: Option<EnterEdit> = None;
    let mut blur_after_drag = false;
    {
        let st = ui.local::<ParamFieldState>(id);
        if edit == Some(morf::Edit::Begin) && !reset {
            (
                st.pressing,
                st.dragging,
                st.base,
                st.last,
                st.raw_travel,
                st.travel,
            ) = (true, false, v.norm(), v.norm(), 0.0, 0.0);
        }
        if st.pressing && delta_y != 0.0 {
            st.raw_travel += -delta_y;
            st.travel += -delta_y * if shift { FINE_DRAG } else { 1.0 };
            if !st.dragging && st.raw_travel.abs() >= DRAG_THRESHOLD_PX {
                st.dragging = true;
                v.begin();
            }
            if st.dragging {
                st.travel = clamp_scrub_travel(st.travel, st.base);
                let next = snap(st.base + f64::from(st.travel / SCRUB_EXTENT_PX), steps);
                if (next - st.last).abs() > f64::EPSILON {
                    v.set(next);
                    (st.last, changed) = (next, true);
                }
            }
        }
        if st.pressing
            && (edit == Some(morf::Edit::End) || (edit != Some(morf::Edit::Begin) && !active))
        {
            if st.dragging {
                v.end();
                blur_after_drag = true;
            } else if edit == Some(morf::Edit::End) && !reset {
                enter_edit = Some(EnterEdit::SelectAll { fresh_click: true });
            }
            (st.pressing, st.dragging) = (false, false);
        }
    }
    if blur_after_drag && ui.focused(id) {
        ui.blur();
    }
    if enter_edit.is_none() && !ui.local::<ParamFieldState>(id).pressing {
        let w = ui.wheel_over(id);
        let dir = if w.y.abs() >= w.x.abs() {
            if w.y.abs() > 1e-4 { -w.y.signum() } else { 0.0 }
        } else if w.x.abs() > 1e-4 {
            w.x.signum()
        } else {
            0.0
        };
        if dir != 0.0 {
            let step = if steps > 0 { 1.0 / steps as f64 } else { 0.05 };
            let fine = if shift && steps == 0 { 0.1 } else { 1.0 };
            let before = v.norm();
            let next = snap(before + f64::from(dir) * step * fine, steps);
            if (next - before).abs() > f64::EPSILON {
                commit(v, next);
                changed = true;
            }
        }
    }
    if enter_edit.is_none() && ui.focused(id) && !ui.local::<ParamFieldState>(id).pressing {
        if ui.focus_visible(id) {
            let enter_pressed = ui
                .keys()
                .iter()
                .any(|k| k.key == Key::Enter && !k.mods.ctrl && !k.mods.alt && !k.mods.meta);
            if enter_pressed {
                enter_edit = Some(EnterEdit::SelectAll { fresh_click: false });
            } else {
                let typed = ui.take_text(id);
                let seed = match typed {
                    Some(ref s) if !s.is_empty() && s.chars().all(is_numeric_trigger) => {
                        Some(s.clone())
                    }
                    Some(_) => None,
                    None => {
                        let s: String = ui
                            .keys()
                            .iter()
                            .filter(|k| !k.mods.ctrl && !k.mods.alt && !k.mods.meta)
                            .filter_map(|k| match k.key {
                                Key::Char(c) if is_numeric_trigger(c) => Some(c),
                                _ => None,
                            })
                            .collect();
                        (!s.is_empty()).then_some(s)
                    }
                };
                if let Some(seed) = seed {
                    enter_edit = Some(EnterEdit::Seed(seed));
                }
            }
        }
        if enter_edit.is_none() {
            let step = if steps > 0 { 1.0 / steps as f64 } else { 0.05 };
            let key_len = ui.keys().len();
            for ki in 0..key_len {
                let k = ui.keys()[ki];
                let fine = if k.mods.shift && steps == 0 { 0.1 } else { 1.0 };
                let next = match k.key {
                    Key::Up | Key::Right => v.norm() + step * fine,
                    Key::Down | Key::Left => v.norm() - step * fine,
                    Key::Home => 0.0,
                    Key::End => 1.0,
                    _ => continue,
                };
                commit(v, snap(next, steps));
                changed = true;
            }
        }
    }
    if let Some(mode) = enter_edit {
        let initial = v.text();
        let (buf, fresh_click, dirty, anchor, caret) = match mode {
            EnterEdit::SelectAll { fresh_click } => {
                let len = initial.len();
                (initial.clone(), fresh_click, false, 0, len)
            }
            EnterEdit::Seed(seed) => {
                let len = seed.len();
                (seed, false, true, len, len)
            }
        };
        {
            let st = ui.local::<ParamFieldState>(id);
            (st.editing, st.fresh_click, st.dirty, st.buf) =
                (true, fresh_click, dirty, buf.clone());
        }
        ui.focus(id);
        let es_view = {
            let es = ui.local::<EntryState>(id);
            es.reset_selected(caret);
            es.anchor = anchor;
            es.caret = caret;
            es.was_focused = true;
            es.pre_edit = Some(initial);
            EntryView {
                caret: es.caret,
                anchor: es.anchor,
                scroll_x: es.scroll_x,
                preedit: String::new(),
            }
        };
        let opts = EntryOpts {
            face: Face::Mono,
            ty: Type::Label,
            ..EntryOpts::default()
        };
        let font = t.fonts.get(opts.face).or(ui.default_font()).cloned();
        let px = t.text.get(opts.ty);
        let pad = t.space.xs;
        let el = draw(
            t,
            &buf,
            &es_view,
            Some(es_view.caret),
            true,
            &opts,
            font,
            px,
            pad,
        )
        .control(A11y::new(v.label(), "textbox"))
        .cursor(Cursor::Text)
        .id(id);
        return Response {
            changed,
            submitted,
            el,
        };
    }

    Response {
        changed,
        submitted,
        el: param_readout(ui, t, id, v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_nav_distinguishes_macos_and_linux_win_modifiers() {
        let plain = Mods::default();
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        let meta = Mods {
            meta: true,
            ..Mods::default()
        };

        // macOS: Cmd+Arrow -> Line, Option+Arrow -> Word, Ctrl+Arrow -> Char
        assert_eq!(arrow_nav(plain, true), NavUnit::Char);
        assert_eq!(arrow_nav(meta, true), NavUnit::Line);
        assert_eq!(arrow_nav(alt, true), NavUnit::Word);
        assert_eq!(arrow_nav(ctrl, true), NavUnit::Char);

        // Linux / Windows: Ctrl+Arrow -> Word, Alt+Arrow -> Word, Meta+Arrow -> Line
        assert_eq!(arrow_nav(plain, false), NavUnit::Char);
        assert_eq!(arrow_nav(ctrl, false), NavUnit::Word);
        assert_eq!(arrow_nav(alt, false), NavUnit::Word);
        assert_eq!(arrow_nav(meta, false), NavUnit::Line);
    }

    #[test]
    fn word_span_selects_non_word_runs_and_never_returns_empty() {
        let s = "-12.5 dB";
        assert_eq!(&s[word_span(s, 0).0..word_span(s, 0).1], "-");
        assert_eq!(&s[word_span(s, 1).0..word_span(s, 1).1], "12");
        assert_eq!(&s[word_span(s, 2).0..word_span(s, 2).1], "12");
        assert_eq!(&s[word_span(s, 3).0..word_span(s, 3).1], ".");
        assert_eq!(&s[word_span(s, 4).0..word_span(s, 4).1], "5");
        assert_eq!(&s[word_span(s, 5).0..word_span(s, 5).1], " ");
        assert_eq!(&s[word_span(s, 6).0..word_span(s, 6).1], "dB");
        assert_eq!(&s[word_span(s, 7).0..word_span(s, 7).1], "dB");
        assert_eq!(&s[word_span(s, s.len()).0..word_span(s, s.len()).1], "dB");

        let dots = "a...b";
        for i in 1..4 {
            let (lo, hi) = word_span(dots, i);
            assert_eq!(&dots[lo..hi], "...", "index {i}");
        }
        let spaces = "   ";
        for i in 0..=spaces.len() {
            let (lo, hi) = word_span(spaces, i);
            assert_eq!(&spaces[lo..hi], "   ", "index {i}");
        }
    }

    #[test]
    fn clamp_scrub_travel_guards_non_finite_travel() {
        assert_eq!(clamp_scrub_travel(f32::NAN, 0.5), 0.0);
        assert_eq!(clamp_scrub_travel(f32::INFINITY, 0.0), 0.0);
        assert_eq!(clamp_scrub_travel(f32::NEG_INFINITY, 1.0), 0.0);
        assert!((clamp_scrub_travel(200.0, 0.8) - 24.0).abs() < 1e-4);
    }

    #[test]
    fn altgr_a_types_text_instead_of_select_all_while_command_a_selects_all() {
        use morf::prelude::{Input, KeyPress, Size};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut value) = (Ui::default(), "abc".to_owned());
        let step = |ui: &mut Ui, input: Input, value: &mut String| {
            ui.begin_frame(input, Size::new(200.0, 40.0), 1.0 / 60.0);
            let el = entry(ui, &t, "e", value, &opts).el;
            let _ = ui.end_frame(el);
        };
        let key_text = |ctrl, alt, meta, text: &str| Input {
            keys: vec![KeyPress {
                key: Key::Char('a'),
                mods: Mods {
                    ctrl,
                    alt,
                    meta,
                    shift: false,
                },
            }],
            text: text.into(),
            ..Input::default()
        };

        step(&mut ui, Input::default(), &mut value);
        ui.focus("e");
        step(&mut ui, Input::default(), &mut value);

        // AltGr+A arrives as ctrl+alt + 'a' + "ą" — must append, not select all.
        step(&mut ui, key_text(true, true, false, "ą"), &mut value);
        assert_eq!(value, "abcą");

        // Ctrl+A and Cmd+A select all so subsequent text replaces the entire value.
        step(&mut ui, key_text(true, false, false, "x"), &mut value);
        assert_eq!(value, "x");
        step(&mut ui, key_text(false, false, true, "y"), &mut value);
        assert_eq!(value, "y");
    }

    #[test]
    fn focused_entry_publishes_clamped_caret_ime_rect_across_typing_scroll_and_blur() {
        use morf::prelude::{Input, KeyPress, Size, col};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut value) = (Ui::default(), String::new());
        let step = |ui: &mut Ui, input: Input, value: &mut String| {
            ui.begin_frame(input, Size::new(240.0, 80.0), 1.0 / 60.0);
            let field = entry(ui, &t, "ime_entry", value, &opts).el.w(100.0);
            let root = col([field]).pad(16.0);
            ui.end_frame(root).ime
        };

        // Unfocused entry emits no IME cursor rect.
        let ime_unfocused = step(&mut ui, Input::default(), &mut value);
        assert_eq!(ime_unfocused, None);
        let box_rect = ui.rect("ime_entry").expect("entry laid out");
        let pad = t.space.xs;

        // Focus with empty text -> caret sits at inner left edge.
        ui.focus("ime_entry");
        let (pos0, sz0) = step(&mut ui, Input::default(), &mut value).expect("focused IME rect");
        assert!((pos0.x - (box_rect.x + pad)).abs() < 1e-3);
        assert!((pos0.y - (box_rect.y + pad)).abs() < 1e-3);
        assert!((sz0.h - (box_rect.h - 2.0 * pad)).abs() < 1e-3);

        // Typing advances caret X by exact glyph advance.
        let (pos_abc, _) = step(
            &mut ui,
            Input {
                text: "abc".into(),
                ..Input::default()
            },
            &mut value,
        )
        .expect("IME rect after typing");
        assert_eq!(value, "abc");
        let expected_dx = width(None, "abc", t.text.get(opts.ty));
        assert!(
            ((pos_abc.x - pos0.x) - expected_dx).abs() < 1e-3,
            "caret x should advance by {expected_dx}, got {}",
            pos_abc.x - pos0.x
        );

        // Long text forces horizontal scroll (`scroll_x > 0`), keeping caret rect clamped inside
        // the visible entry box rather than reporting off-box coordinates.
        let (pos_scrolled, sz_scrolled) = step(
            &mut ui,
            Input {
                text: "defghijklmnopqrstuvwxyz0123456789".into(),
                ..Input::default()
            },
            &mut value,
        )
        .expect("IME rect after horizontal scroll");
        assert!(ui.local::<EntryState>("ime_entry").scroll_x > 0.0);
        assert!(
            pos_scrolled.x >= box_rect.x + pad - 1e-3
                && pos_scrolled.x + sz_scrolled.w <= box_rect.x + box_rect.w - pad + 1e-3,
            "scrolled caret ({pos_scrolled:?}, {sz_scrolled:?}) must stay clamped inside {box_rect:?}"
        );

        // Home scrolls back to x0.
        let (pos_home, _) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Home,
                    mods: Mods::default(),
                }],
                ..Input::default()
            },
            &mut value,
        )
        .expect("IME rect after Home");
        assert!((pos_home.x - (box_rect.x + pad)).abs() < 1e-3);

        // Blur clears IME cursor rect.
        ui.blur();
        assert_eq!(step(&mut ui, Input::default(), &mut value), None);
    }

    #[test]
    fn focused_entry_ime_rect_tracks_same_frame_layout_move_with_motion_off() {
        use morf::prelude::{Input, MotionPolicy, Size, col};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut value) = (Ui::default(), "hi".to_owned());
        ui.set_motion_policy(MotionPolicy::Off);
        let pad = t.space.xs;

        let step = |ui: &mut Ui, top_pad: f32, value: &mut String| {
            ui.begin_frame(Input::default(), Size::new(240.0, 200.0), 1.0 / 60.0);
            let field = entry(ui, &t, "moving_entry", value, &opts).el.w(120.0);
            let root = col([field]).pad((top_pad, 0.0, 0.0, 0.0));
            ui.end_frame(root).ime
        };

        let _ = step(&mut ui, 14.0, &mut value);
        ui.focus("moving_entry");
        let (pos1, _) = step(&mut ui, 14.0, &mut value).expect("IME rect at y=14");
        assert!((pos1.y - (14.0 + pad)).abs() < 1e-3);

        // Move the entry to y=110 on this exact frame (no blink under MotionPolicy::Off):
        // frame.ime must immediately report y=110 + pad with zero 1-frame lag.
        let (pos2, _) = step(&mut ui, 110.0, &mut value).expect("IME rect at y=110");
        assert!(
            (pos2.y - (110.0 + pad)).abs() < 1e-3,
            "expected same-frame y={}, got {}",
            110.0 + pad,
            pos2.y
        );
    }
}
