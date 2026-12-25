//! Text or a number edited where it is shown.

use morf::prelude::{Button, Key};

use super::event::is_shortcut;
use super::{Behavior, Edit, Event, Flow, Geometry, Tx};

/// Opens on a double click, or on Enter under a focus ring, with everything selected. Enter or
/// losing the focus commits; Escape reverts. The element needs the `"textbox"` role while
/// [`InlineEditState::is_editing`], so the host sends it typed text.
#[derive(Debug, Clone, Copy, Default)]
pub struct InlineEdit {
    valid: Option<fn(&str) -> bool>,
}

impl InlineEdit {
    #[must_use]
    pub const fn new() -> Self {
        Self { valid: None }
    }

    /// Only text that reads as a finite number commits.
    #[must_use]
    pub fn number() -> Self {
        Self::new().valid(|s| s.trim().parse::<f64>().is_ok_and(f64::is_finite))
    }

    /// Text that fails `valid` reverts instead of committing.
    #[must_use]
    pub const fn valid(mut self, valid: fn(&str) -> bool) -> Self {
        self.valid = Some(valid);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct InlineEditState {
    tx: Tx<String>,
    /// Byte offset of the caret, always on a `char` boundary.
    caret: usize,
    all: bool,
}

impl InlineEditState {
    #[must_use]
    pub const fn is_editing(&self) -> bool {
        self.tx.is_open()
    }

    /// The text to draw while editing.
    #[must_use]
    pub fn draft(&self) -> Option<&str> {
        self.tx.live().map(String::as_str)
    }

    /// The caret as a byte offset into [`Self::draft`].
    #[must_use]
    pub const fn caret(&self) -> usize {
        self.caret
    }

    /// Whether the whole draft is selected, so typing replaces it.
    #[must_use]
    pub const fn selects_all(&self) -> bool {
        self.all
    }

    pub(super) fn open(&mut self, value: &str, out: &mut Vec<Edit<String>>) {
        self.tx.begin(value.to_owned(), out);
        (self.caret, self.all) = (value.len(), !value.is_empty());
    }

    /// Replaces the selection, or `cut` around the caret, with `text`.
    fn splice(
        &mut self,
        value: &mut String,
        cut: std::ops::Range<usize>,
        text: &str,
        out: &mut Vec<Edit<String>>,
    ) {
        let Some(mut next) = self.tx.live().cloned() else {
            return;
        };
        let cut = if self.all { 0..next.len() } else { cut };
        self.caret = cut.start + text.len();
        self.all = false;
        next.replace_range(cut, text);
        self.tx.preview(value, next, out);
    }
}

impl Behavior for InlineEdit {
    type Value = String;
    type State = InlineEditState;
    type Out = Edit<String>;

    fn event(
        &self,
        s: &mut InlineEditState,
        value: &mut String,
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<Edit<String>> {
        let mut out = Vec::new();
        let Some(live) = s.draft() else {
            let opens = match event {
                Event::Press {
                    button: Button::Primary,
                    clicks: 2,
                    ..
                } => event.is_finite(),
                Event::Key { press, ring: true } => {
                    press.key == Key::Enter && !is_shortcut(press.mods)
                }
                _ => false,
            };
            if !opens {
                return Flow::default();
            }
            s.open(value, &mut out);
            return Flow::used(out);
        };
        let (at, len) = (s.caret, live.len());
        let left = live[..at].char_indices().next_back().map_or(0, |(i, _)| i);
        let right = live[at..].chars().next().map_or(len, |c| at + c.len_utf8());
        match *event {
            _ if event.cancels() => s.tx.cancel(value, &mut out),
            Event::Blur
            | Event::Outside
            | Event::Key {
                press:
                    morf::prelude::KeyPress {
                        key: Key::Enter, ..
                    },
                ..
            } => {
                if self.valid.is_none_or(|ok| ok(live)) {
                    s.tx.commit(&mut out);
                } else {
                    s.tx.cancel(value, &mut out);
                }
            }
            Event::Text(text) => {
                let text: String = text.chars().filter(|c| !c.is_control()).collect();
                if !text.is_empty() {
                    s.splice(value, at..at, &text, &mut out);
                }
            }
            Event::Key { press, .. } => match press.key {
                Key::Backspace => s.splice(value, left..at, "", &mut out),
                Key::Delete => s.splice(value, at..right, "", &mut out),
                Key::Char('a' | 'A') if press.mods.command() => s.all = true,
                Key::Home => (s.caret, s.all) = (0, false),
                Key::End => (s.caret, s.all) = (len, false),
                Key::Left => (s.caret, s.all) = (if s.all { 0 } else { left }, false),
                Key::Right => (s.caret, s.all) = (if s.all { len } else { right }, false),
                // Space and plain characters arrive again as text; shortcuts are not ours.
                Key::Space | Key::Char(_) if !is_shortcut(press.mods) => {}
                _ => return Flow::default(),
            },
            // Clicks inside the open field are the field's.
            Event::Press { .. } => {}
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &InlineEditState) -> bool {
        s.is_editing()
    }

    fn wants_text(s: &InlineEditState) -> bool {
        s.is_editing()
    }
}

#[cfg(test)]
mod tests {
    use morf::prelude::{Key, KeyPress, Mods};

    use super::*;

    #[test]
    fn altgr_a_types_text_without_selecting_all_while_command_a_selects_all() {
        let (b, g) = (InlineEdit::new(), Geometry::default());
        let (mut s, mut v) = (InlineEditState::default(), "abc".to_owned());
        let key = |k, mods, ring| Event::Key {
            press: KeyPress { key: k, mods },
            ring,
        };
        let _ = b.event(&mut s, &mut v, &key(Key::Enter, Mods::default(), true), &g);
        let _ = b.event(&mut s, &mut v, &Event::key(Key::Right), &g);
        assert!(!s.selects_all() && s.caret() == 3);

        // AltGr+A arrives as ctrl+alt + Key::Char('a') + typed text "ą" — must not select all.
        let altgr = Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        };
        let _ = b.event(&mut s, &mut v, &key(Key::Char('a'), altgr, false), &g);
        assert!(!s.selects_all(), "AltGr+A must not trigger Select All");
        let _ = b.event(&mut s, &mut v, &Event::Text("ą"), &g);
        assert_eq!(s.draft(), Some("abcą"));

        // Ctrl+A and Cmd+A still trigger Select All.
        for mods in [
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            Mods {
                meta: true,
                ..Mods::default()
            },
        ] {
            let _ = b.event(&mut s, &mut v, &Event::key(Key::Right), &g);
            let _ = b.event(&mut s, &mut v, &key(Key::Char('a'), mods, false), &g);
            assert!(s.selects_all(), "mods {mods:?} + A must select all");
        }
        let _ = b.event(&mut s, &mut v, &Event::Text("z"), &g);
        assert_eq!(s.draft(), Some("z"));
    }
}
