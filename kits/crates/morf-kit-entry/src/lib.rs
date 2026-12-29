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
use morf::prelude::{A11y, Align, Color, Cursor, El, Font, Ime, Key, Len, Mods, row};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{fill_at, outline, solid};
use morf_kit::{
    ClipboardWriteStatus, ClipboardWriteToken, Face, Response, Side, Tokens, Tone, Type, icon,
    take_clipboard_write_result_for, write_clipboard,
};
use morf_kit_controls::{MenuItem, context_menu, item, separator};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryMenuAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingCut {
    expected_value: String,
    lo: usize,
    hi: usize,
    token: Option<ClipboardWriteToken>,
}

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
    menu_open: bool,
    menu_pos: (f32, f32),
    pending_paste: bool,
    pending_cut: Option<PendingCut>,
    secondary_was_down: bool,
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
        self.menu_open = false;
        self.pending_paste = false;
        self.pending_cut = None;
        self.secondary_was_down = false;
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

fn cut_selection(st: &mut EntryState, value: &str, secret: bool, copy: &mut Option<String>) {
    if secret {
        // Cut is disabled on secret entries (matching the context menu) so keyboard Cut never
        // leaks secret text or silently deletes it without copying.
        st.pending_cut = None;
        return;
    }
    let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
    if lo < hi {
        // Defer deletion until the host confirms this exact clipboard write succeeded so a locked
        // or unavailable OS clipboard (or a superseding write) never destroys selected text.
        *copy = Some(value[lo..hi].to_owned());
        st.pending_cut = Some(PendingCut {
            expected_value: value.to_owned(),
            lo,
            hi,
            token: None,
        });
    }
}

fn copy_selection(st: &mut EntryState, value: &str, secret: bool, copy: &mut Option<String>) {
    if !secret {
        st.pending_cut = None;
        let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
        *copy = Some(if lo < hi {
            value[lo..hi].to_owned()
        } else {
            value.to_owned()
        });
    }
}

fn paste_text(
    st: &mut EntryState,
    value: &mut String,
    text: &str,
    max_len: Option<usize>,
    changed: &mut bool,
) {
    let clean: String = text.chars().filter(|&c| valid(c)).collect();
    if clean.is_empty() {
        return;
    }
    let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
    if lo == hi && max_len.is_some_and(|m| value.chars().count() >= m) {
        return;
    }
    push_undo(st, value);
    if lo < hi {
        value.drain(lo..hi);
        (st.caret, st.anchor) = (lo, lo);
        *changed = true;
    }
    *changed |= insert(value, &mut st.caret, &clean, max_len);
    st.anchor = st.caret;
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
    let (rect, mods) = (ui.rect(id), ui.mods());
    // Escape also blurs in `begin_frame`, so it is read whether or not the entry still has focus
    // (and even when an enclosing panel like a modal form pre-claimed Escape on this entry's behalf).
    let escape = ui.keys().iter().any(|k| k.key == Key::Escape);
    let keys = if focused {
        ui.keys().to_vec()
    } else {
        Vec::new()
    };
    let typed = ui.take_text(id);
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
    let secondary_down = ui.last_buttons().secondary;
    let hovered = ui.hovered(id);
    let (menu_was_open, pending_paste_was_set, pending_cut_token, sec_was_down) = {
        let st = ui.local::<EntryState>(id);
        let prev = (
            st.menu_open,
            st.pending_paste,
            st.pending_cut.as_ref().and_then(|p| p.token),
            st.secondary_was_down,
        );
        st.secondary_was_down = secondary_down;
        prev
    };
    let sec_just_pressed = secondary_down
        && !sec_was_down
        && hovered
        && !ui.last_buttons().primary
        && ui.active_id().is_none()
        && !dragging;
    let shift_f10 = focused
        && keys
            .iter()
            .any(|k| k.key == Key::F(10) && k.mods.shift && !k.mods.alt && !k.mods.command());
    // Read `ui.last_pointer()` only when placing/dragging the caret or opening the context menu so
    // idle entries do not defeat `Driver::advance`'s `skip_hover` fast path.
    let ptr = if dbl || pressed || dragging || sec_just_pressed {
        ui.last_pointer()
    } else {
        None
    };
    let async_clip = if focused && pending_paste_was_set {
        ui.take_clipboard_response()
            .or_else(|| ui.take_clipboard().map(Some))
    } else {
        None
    };
    let clip_write_status = pending_cut_token.map(|tok| take_clipboard_write_result_for(ui, tok));
    let mut paste = if focused { ui.take_paste() } else { None };
    let clip_in = if focused { ui.clipboard_in() } else { None };
    let (mut changed, mut submitted, mut copy, mut request_clipboard, mut ime_rect) =
        (false, false, None, false, None);
    let (mut menu_open, menu_pos, lo, hi) = {
        let st = ui.local::<EntryState>(id);
        st.submitted = false;
        match clip_write_status {
            Some(ClipboardWriteStatus::Completed(succeeded)) => {
                if let Some(pending) = st.pending_cut.take()
                    && succeeded
                    && *value == pending.expected_value
                    && pending.lo < pending.hi
                    && pending.hi <= value.len()
                    && value.is_char_boundary(pending.lo)
                    && value.is_char_boundary(pending.hi)
                {
                    push_undo(st, value);
                    value.drain(pending.lo..pending.hi);
                    (st.caret, st.anchor) = (pending.lo, pending.lo);
                    changed = true;
                }
            }
            Some(ClipboardWriteStatus::Superseded) => {
                // Another widget queued a newer clipboard write; abandon this cut without
                // stealing the newer acknowledgement or deleting uncopied text.
                st.pending_cut = None;
            }
            Some(ClipboardWriteStatus::Pending) | None => {}
        }
        if let Some(clip_opt) = async_clip {
            st.pending_paste = false;
            st.pending_cut = None;
            (st.caret, st.anchor) = (clamp(value, st.caret), clamp(value, st.anchor));
            if let Some(p) = clip_opt {
                paste_text(st, value, &p, opts.max_len, &mut changed);
            }
        }
        if st.was_focused && escape && !menu_was_open {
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
            st.pending_paste = false;
            st.pending_cut = None;
        }
        if focused {
            if !st.was_focused {
                (st.pre_edit, st.was_focused) = (Some(value.clone()), true);
            }
            if !st.initialized {
                (st.caret, st.anchor, st.initialized) = (value.len(), value.len(), true);
            }
        } else if !menu_was_open {
            (st.pre_edit, st.was_focused, st.pending_paste) = (None, false, false);
            st.pending_cut = None;
        }
        (st.caret, st.anchor) = (clamp(value, st.caret), clamp(value, st.anchor));
        let local_x =
            |p: morf::Vec2, r: morf::Rect, scroll: f32| (p.x - r.x - pad + scroll).max(0.0);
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
                let shift_only = k.mods.shift && !k.mods.ctrl && !k.mods.alt && !k.mods.meta;
                let ctrl_only = k.mods.ctrl && !k.mods.shift && !k.mods.alt && !k.mods.meta;
                let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
                let cut = |st: &mut EntryState, v: &mut String| {
                    v.drain(lo..hi);
                    (st.caret, st.anchor) = (lo, lo);
                };
                match k.key {
                    Key::Delete if shift_only => {
                        cut_selection(st, value, opts.secret, &mut copy);
                    }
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
                                st.caret
                                    + value[st.caret..].chars().next().map_or(0, char::len_utf8)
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
                            (st.caret, st.anchor, changed) =
                                (clamp(value, c), clamp(value, a), true);
                        }
                    }
                    Key::Char('z' | 'Z') if accel && k.mods.shift => {
                        if let Some((v, c, a)) = st.redo.pop() {
                            push_history(&mut st.undo, value, st.caret, st.anchor);
                            *value = v;
                            (st.caret, st.anchor, changed) =
                                (clamp(value, c), clamp(value, a), true);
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
                            (st.caret, st.anchor, changed) =
                                (clamp(value, c), clamp(value, a), true);
                        }
                    }
                    Key::Char('x' | 'X') if accel && lo < hi => {
                        cut_selection(st, value, opts.secret, &mut copy);
                    }
                    Key::Char('c' | 'C') if accel && !opts.secret => {
                        copy_selection(st, value, opts.secret, &mut copy);
                    }
                    Key::Insert if ctrl_only && !opts.secret => {
                        copy_selection(st, value, opts.secret, &mut copy);
                    }
                    Key::Char('v' | 'V') if accel => {
                        if let Some(p) = paste.take().or_else(|| clip_in.clone()) {
                            paste_text(st, value, &p, opts.max_len, &mut changed);
                            pasted = true;
                        } else {
                            request_clipboard = true;
                            st.pending_paste = true;
                        }
                    }
                    Key::Insert if shift_only => {
                        if let Some(p) = paste.take().or_else(|| clip_in.clone()) {
                            paste_text(st, value, &p, opts.max_len, &mut changed);
                            pasted = true;
                        } else {
                            request_clipboard = true;
                            st.pending_paste = true;
                        }
                    }
                    _ => {}
                }
            }
            for text in [if pasted { None } else { paste.take() }, typed]
                .into_iter()
                .flatten()
            {
                st.pending_cut = None;
                paste_text(st, value, &text, opts.max_len, &mut changed);
            }
            if changed && copy.is_none() {
                st.pending_cut = None;
            }
        }
        let mut menu_open = st.menu_open;
        let mut menu_pos = st.menu_pos;
        if sec_just_pressed {
            if !st.initialized {
                (st.caret, st.anchor, st.initialized) = (value.len(), value.len(), true);
            }
            menu_open = true;
            menu_pos = ptr.map_or_else(
                || rect.map_or((0.0, 0.0), |r| (r.x + r.w * 0.5, r.y + r.h * 0.5)),
                |p| (p.x, p.y),
            );
        } else if shift_f10 {
            menu_open = true;
            menu_pos = rect.map_or((0.0, 0.0), |r| (r.x + r.w * 0.5, r.y + r.h * 0.5));
        }
        let (lo, hi) = (st.caret.min(st.anchor), st.caret.max(st.anchor));
        (menu_open, menu_pos, lo, hi)
    };
    let mut refocus_entry = false;
    let mut menu_el = None;
    if menu_was_open || menu_open {
        let shortcut_mod = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        let items: Vec<MenuItem<EntryMenuAction>> = if menu_open {
            vec![
                item("Cut", EntryMenuAction::Cut)
                    .shortcut(format!("{shortcut_mod}+X"))
                    .disabled(lo == hi || opts.secret),
                item("Copy", EntryMenuAction::Copy)
                    .shortcut(format!("{shortcut_mod}+C"))
                    .disabled(opts.secret || value.is_empty()),
                item("Paste", EntryMenuAction::Paste).shortcut(format!("{shortcut_mod}+V")),
                separator(),
                item("Select All", EntryMenuAction::SelectAll)
                    .shortcut(format!("{shortcut_mod}+A"))
                    .disabled(value.is_empty()),
            ]
        } else {
            Vec::new()
        };
        let (el, picked) = context_menu(ui, t, id, menu_pos, &mut menu_open, items);
        if menu_was_open && !menu_open && escape {
            morf_kit::behavior::consume_escape(ui);
        }
        if menu_open {
            menu_el = Some(el);
        }
        if let Some(act) = picked {
            let immediate_clip = if act == EntryMenuAction::Paste {
                ui.take_paste().or_else(|| ui.take_clipboard())
            } else {
                None
            };
            let st = ui.local::<EntryState>(id);
            (st.caret, st.anchor) = (clamp(value, st.caret), clamp(value, st.anchor));
            match act {
                EntryMenuAction::Cut => {
                    cut_selection(st, value, opts.secret, &mut copy);
                }
                EntryMenuAction::Copy => {
                    copy_selection(st, value, opts.secret, &mut copy);
                }
                EntryMenuAction::Paste => {
                    if let Some(p) = immediate_clip {
                        paste_text(st, value, &p, opts.max_len, &mut changed);
                    } else {
                        request_clipboard = true;
                        st.pending_paste = true;
                    }
                }
                EntryMenuAction::SelectAll => {
                    (st.anchor, st.caret) = (0, value.len());
                }
            }
            refocus_entry = true;
        }
        let menu_closed_unfocused =
            menu_was_open && !menu_open && !refocus_entry && !ui.focused(id);
        let st = ui.local::<EntryState>(id);
        st.menu_open = menu_open;
        st.menu_pos = menu_pos;
        if menu_closed_unfocused {
            (st.pre_edit, st.was_focused, st.pending_paste) = (None, false, false);
            st.pending_cut = None;
        }
    }
    let eff_focused = (focused || refocus_entry) && !submitted;
    let view = {
        let st = ui.local::<EntryState>(id);
        if eff_focused || changed {
            let view_w = rect.map_or(f32::MAX, |r| (r.w - 2.0 * pad).max(1.0));
            let mut prefix = shown(&value[..st.caret], opts.secret);
            if !st.preedit.is_empty() {
                prefix.push_str(&shown(&st.preedit, opts.secret));
            }
            let cx = width(font.as_ref(), &prefix, px);
            if cx - st.scroll_x > view_w {
                st.scroll_x = cx - view_w;
            }
            if cx < st.scroll_x {
                st.scroll_x = cx;
            }
            st.scroll_x = st.scroll_x.max(0.0);
            if eff_focused {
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
        EntryView {
            caret: st.caret,
            anchor: st.anchor,
            scroll_x: st.scroll_x,
            preedit: if st.preedit.is_empty() {
                String::new()
            } else {
                st.preedit.clone()
            },
        }
    };
    if let Some(c) = copy {
        let token = write_clipboard(ui, c);
        let st = ui.local::<EntryState>(id);
        if let Some(pending) = st.pending_cut.as_mut() {
            pending.token = Some(token);
        }
    }
    if request_clipboard {
        ui.request_clipboard();
    }
    if submitted {
        ui.blur();
    } else {
        if refocus_entry {
            ui.focus(id);
        }
        if let Some(r) = ime_rect {
            ui.set_ime_local_rect(id, r);
        }
    }
    let caret = (eff_focused && ui.caret_visible()).then_some(view.caret);
    let mut el = draw(t, value, &view, caret, eff_focused, opts, font, px, pad)
        .control(A11y::new(opts.placeholder.clone(), "textbox"))
        .cursor(Cursor::Text)
        .id(id);
    if let Some(m) = menu_el {
        el.children.push(m);
    }
    Response {
        changed,
        submitted,
        el,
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

        // Platform Command+A (Cmd+A on macOS, Ctrl+A on Windows/Linux) selects all so subsequent
        // text replaces the entire value; the off-platform modifier does not select all.
        let (cmd_ctrl, cmd_meta) = (!cfg!(target_os = "macos"), cfg!(target_os = "macos"));
        step(
            &mut ui,
            key_text(cmd_ctrl, false, cmd_meta, "x"),
            &mut value,
        );
        assert_eq!(value, "x");
        step(
            &mut ui,
            key_text(!cmd_ctrl, false, !cmd_meta, "y"),
            &mut value,
        );
        assert_eq!(value, "xy");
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

    #[test]
    fn idle_entry_preserves_driver_skip_hover() {
        use morf::prelude::{Buttons, Driver, Input, PointerInput, Size, Vec2, View};

        struct EntryView(Tokens, String);

        impl View for EntryView {
            fn build(&mut self, ui: &mut Ui) -> El {
                entry(
                    ui,
                    &self.0,
                    "idle_entry",
                    &mut self.1,
                    &EntryOpts::default(),
                )
                .el
                .w(160.0)
            }
        }

        let mut drv = Driver::new(
            EntryView(Tokens::studio(), "hello".to_owned()),
            Ui::default(),
            Size::new(240.0, 80.0),
            1.0,
        );
        assert!(drv.advance(1.0 / 60.0).is_some());
        let hover = |x: f32| {
            Input::from(PointerInput {
                pos: Some(Vec2::new(x, 12.0)),
                down: Buttons::NONE,
                ..PointerInput::default()
            })
        };
        drv.push_input(hover(20.0));
        let _ = drv.advance(1.0 / 60.0);
        drv.push_input(hover(28.0));
        assert!(
            drv.advance(1.0 / 60.0).is_none(),
            "idle entry() must not read last_pointer() and defeat Driver skip_hover"
        );
    }

    #[test]
    fn cut_defers_deletion_until_clipboard_write_succeeds_and_preserves_on_failure() {
        use morf::prelude::{Input, KeyPress, Size};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut value) = (Ui::default(), "hello world".to_owned());
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };

        let step = |ui: &mut Ui, input: Input, value: &mut String| {
            ui.begin_frame(input, Size::new(240.0, 48.0), 1.0 / 60.0);
            let resp = entry(ui, &t, "cut_entry", value, &opts);
            let changed = resp.changed;
            let out = ui.end_frame(resp.el);
            (changed, out.clipboard)
        };

        // Initial layout + focus + select all.
        let _ = step(&mut ui, Input::default(), &mut value);
        ui.focus("cut_entry");
        let _ = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('a'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut value,
        );

        // 1. Ctrl/Cmd+X queues clipboard payload WITHOUT deleting text before host ack.
        let (changed, clip) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut value,
        );
        assert!(
            !changed,
            "cut must not mutate value before clipboard write ack"
        );
        assert_eq!(clip.as_deref(), Some("hello world"));
        assert_eq!(value, "hello world");

        // 2. Host reports clipboard write failure -> text & selection remain intact.
        ui.acknowledge_clipboard_write(false);
        let (changed, clip) = step(&mut ui, Input::default(), &mut value);
        assert!(
            !changed,
            "failed clipboard write must leave entry unchanged"
        );
        assert_eq!(clip, None);
        assert_eq!(value, "hello world");
        {
            let st = ui.local::<EntryState>("cut_entry");
            assert_eq!(st.anchor.min(st.caret), 0);
            assert_eq!(st.anchor.max(st.caret), value.len());
        }

        // 3. Shift+Delete queues clipboard payload, and host ack(true) deletes selection + records undo.
        let (changed, clip) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Delete,
                    mods: shift,
                }],
                ..Input::default()
            },
            &mut value,
        );
        assert!(!changed);
        assert_eq!(clip.as_deref(), Some("hello world"));
        assert_eq!(value, "hello world");

        ui.acknowledge_clipboard_write(true);
        let (changed, _) = step(&mut ui, Input::default(), &mut value);
        assert!(
            changed,
            "successful clipboard write ack must delete selection"
        );
        assert_eq!(value, "");

        // Undo restores the cut text cleanly.
        let (changed, _) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('z'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut value,
        );
        assert!(changed);
        assert_eq!(value, "hello world");
    }

    #[test]
    fn superseded_cut_does_not_steal_newer_writers_ack_or_delete_text() {
        use morf::prelude::{Input, KeyPress, Size, col};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut a, mut b) = (
            Ui::default(),
            "entry alpha".to_owned(),
            "entry beta".to_owned(),
        );
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };

        let step = |ui: &mut Ui, input: Input, a: &mut String, b: &mut String| {
            ui.begin_frame(input, Size::new(240.0, 96.0), 1.0 / 60.0);
            let ra = entry(ui, &t, "entry_a", a, &opts);
            let rb = entry(ui, &t, "entry_b", b, &opts);
            let changed_a = ra.changed;
            let changed_b = rb.changed;
            let out = ui.end_frame(col([ra.el, rb.el]));
            (changed_a, changed_b, out.clipboard)
        };

        let _ = step(&mut ui, Input::default(), &mut a, &mut b);
        // Focus Entry A, select all, and start Cut (no ack yet).
        ui.focus("entry_a");
        let _ = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('a'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut a,
            &mut b,
        );
        let (ca, _, clip) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut a,
            &mut b,
        );
        assert!(!ca);
        assert_eq!(clip.as_deref(), Some("entry alpha"));
        assert_eq!(a, "entry alpha");

        // Before Entry A's ack arrives, Entry B cuts its selection (superseding Entry A).
        ui.focus("entry_b");
        let _ = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('a'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut a,
            &mut b,
        );
        let (_, cb, clip_b) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut a,
            &mut b,
        );
        assert!(!cb);
        assert_eq!(clip_b.as_deref(), Some("entry beta"));

        // Host acknowledges Entry B's write -> Entry A renders first in tree order and must NOT
        // steal the ack or delete "entry alpha", while Entry B receives the ack and cuts cleanly.
        ui.acknowledge_clipboard_write(true);
        let (ca, cb, _) = step(&mut ui, Input::default(), &mut a, &mut b);
        assert!(!ca, "superseded Entry A must not delete text");
        assert!(cb, "newer writer Entry B must receive the write ack");
        assert_eq!(a, "entry alpha");
        assert_eq!(b, "");
    }

    #[test]
    fn direct_ui_set_clipboard_supersedes_pending_entry_cut() {
        use morf::prelude::{Input, KeyPress, Size};

        let (t, opts) = (Tokens::studio(), EntryOpts::default());
        let (mut ui, mut value) = (Ui::default(), "uncopied entry".to_owned());
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };

        let step = |ui: &mut Ui, input: Input, value: &mut String, direct_plugin_copy: bool| {
            ui.begin_frame(input, Size::new(240.0, 48.0), 1.0 / 60.0);
            let resp = entry(ui, &t, "direct_cut", value, &opts);
            let changed = resp.changed;
            if direct_plugin_copy {
                // Direct `Ui::set_clipboard` bypassing `morf_kit::write_clipboard` (e.g. plugin view).
                ui.set_clipboard("plugin text");
            }
            let out = ui.end_frame(resp.el);
            (changed, out.clipboard)
        };

        let _ = step(&mut ui, Input::default(), &mut value, false);
        ui.focus("direct_cut");
        let _ = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('a'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut value,
            false,
        );
        // Entry starts Cut and a direct `ui.set_clipboard("plugin text")` supersedes it in the same frame.
        let (changed, clip) = step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut value,
            true,
        );
        assert!(!changed);
        assert_eq!(clip.as_deref(), Some("plugin text"));
        assert_eq!(value, "uncopied entry");

        // Host acknowledges `"plugin text"` write -> Entry must NOT delete `"uncopied entry"`.
        ui.acknowledge_clipboard_write(true);
        let (changed, _) = step(&mut ui, Input::default(), &mut value, false);
        assert!(
            !changed,
            "direct ui.set_clipboard must supersede pending entry cut"
        );
        assert_eq!(value, "uncopied entry");
    }
}
