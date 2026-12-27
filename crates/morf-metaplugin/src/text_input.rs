//! Single-line text editing with undo, for this example's note and number fields.

use std::collections::VecDeque;
use std::ops::Range;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Modifiers {
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    pub(crate) ctrl_or_cmd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Insert,
    Backspace,
    Delete,
    Enter,
    Escape,
    Char(char),
}

pub(crate) trait Clipboard {
    fn get_text(&self) -> Option<String>;
    fn set_text(&mut self, text: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditKind {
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
pub(crate) struct UndoStack {
    undo: VecDeque<UndoEntry>,
    redo: Vec<UndoEntry>,
    max_entries: usize,
    coalesce_open: bool,
}

impl UndoStack {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            max_entries: max_entries.max(1),
            coalesce_open: false,
        }
    }
    pub(crate) fn break_coalesce(&mut self) {
        self.coalesce_open = false;
    }
    pub(crate) fn record_before_edit(
        &mut self,
        text: &str,
        caret: usize,
        anchor: usize,
        kind: EditKind,
    ) {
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
    pub(crate) fn undo(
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
    pub(crate) fn redo(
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
pub(crate) struct TextInput {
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
    pub(crate) fn with_text(text: impl Into<String>, multiline: bool, max_undo: usize) -> Self {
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
    pub(crate) fn with_max_len(mut self, max_len: Option<usize>) -> Self {
        self.max_len = max_len;
        self
    }
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
    pub(crate) fn caret(&self) -> usize {
        self.caret
    }
    pub(crate) fn selection_range(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }
    pub(crate) fn selected_text(&self) -> &str {
        &self.text[self.selection_range()]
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

    pub(crate) fn insert_str(&mut self, s: &str, kind: EditKind) {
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

    pub(crate) fn handle_key(&mut self, key: Key, mods: Modifiers, cb: &mut dyn Clipboard) -> bool {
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
            Key::Insert if mods.shift && !mods.ctrl_or_cmd && !mods.alt => {
                cb.get_text().is_some_and(|t| {
                    self.insert_str(&t, EditKind::Other);
                    true
                })
            }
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
