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
    clipboard_out: Option<String>,
    clipboard_request: bool,
    pending_paste: bool,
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

    /// Takes any text copied or cut to the OS clipboard during editing.
    #[must_use]
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard_out.take()
    }

    /// Returns `true` if the editor requested an on-demand OS clipboard read and clears the flag.
    #[must_use]
    pub const fn take_clipboard_request(&mut self) -> bool {
        let req = self.clipboard_request;
        self.clipboard_request = false;
        req
    }

    pub(super) fn open(&mut self, value: &str, out: &mut Vec<Edit<String>>) {
        self.tx.begin(value.to_owned(), out);
        (self.caret, self.all) = (value.len(), !value.is_empty());
        self.clipboard_out = None;
        self.clipboard_request = false;
        self.pending_paste = false;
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
            _ if event.cancels() => {
                s.clipboard_request = false;
                s.pending_paste = false;
                s.tx.cancel(value, &mut out);
            }
            Event::Blur
            | Event::Outside
            | Event::Key {
                press:
                    morf::prelude::KeyPress {
                        key: Key::Enter, ..
                    },
                ..
            } => {
                let valid = self.valid.is_none_or(|ok| ok(live));
                s.clipboard_request = false;
                s.pending_paste = false;
                if valid {
                    s.tx.commit(&mut out);
                } else {
                    s.tx.cancel(value, &mut out);
                }
            }
            Event::Text(text) => {
                let text: String = text
                    .chars()
                    .filter(|&c| !c.is_control() && c != '\u{FFFD}')
                    .collect();
                if !text.is_empty() {
                    s.splice(value, at..at, &text, &mut out);
                }
            }
            Event::Paste(text) => {
                s.clipboard_request = false;
                s.pending_paste = false;
                let text: String = text
                    .chars()
                    .filter(|&c| !c.is_control() && c != '\u{FFFD}')
                    .collect();
                if !text.is_empty() {
                    s.splice(value, at..at, &text, &mut out);
                }
            }
            Event::Key { press, .. } => {
                let shift_only =
                    press.mods.shift && !press.mods.ctrl && !press.mods.alt && !press.mods.meta;
                let ctrl_only =
                    press.mods.ctrl && !press.mods.shift && !press.mods.alt && !press.mods.meta;
                match press.key {
                    Key::Backspace => s.splice(value, left..at, "", &mut out),
                    Key::Delete if shift_only => {
                        if !live.is_empty() {
                            s.clipboard_out = Some(live.to_owned());
                            s.splice(value, 0..len, "", &mut out);
                        }
                    }
                    Key::Delete => s.splice(value, at..right, "", &mut out),
                    Key::Char('a' | 'A') if press.mods.command() => s.all = true,
                    Key::Char('c' | 'C') if press.mods.command() => {
                        if !live.is_empty() {
                            s.clipboard_out = Some(live.to_owned());
                        }
                    }
                    Key::Insert if ctrl_only => {
                        if !live.is_empty() {
                            s.clipboard_out = Some(live.to_owned());
                        }
                    }
                    Key::Char('x' | 'X') if press.mods.command() => {
                        if !live.is_empty() {
                            s.clipboard_out = Some(live.to_owned());
                            s.splice(value, 0..len, "", &mut out);
                        }
                    }
                    Key::Char('v' | 'V') if press.mods.command() => {
                        s.clipboard_request = true;
                        s.pending_paste = true;
                    }
                    Key::Insert if shift_only => {
                        s.clipboard_request = true;
                        s.pending_paste = true;
                    }
                    Key::Home => (s.caret, s.all) = (0, false),
                    Key::End => (s.caret, s.all) = (len, false),
                    Key::Left => (s.caret, s.all) = (if s.all { 0 } else { left }, false),
                    Key::Right => (s.caret, s.all) = (if s.all { len } else { right }, false),
                    // Space and plain characters arrive again as text; shortcuts are not ours.
                    Key::Space | Key::Char(_) if !is_shortcut(press.mods) => {}
                    _ => return Flow::default(),
                }
            }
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

    fn take_clipboard(s: &mut InlineEditState) -> Option<String> {
        s.take_clipboard()
    }

    fn take_clipboard_request(s: &mut InlineEditState) -> bool {
        s.take_clipboard_request()
    }

    fn wants_clipboard_response(s: &InlineEditState) -> bool {
        s.pending_paste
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

        // Platform Command+A (Cmd+A on macOS, Ctrl+A on Windows/Linux) selects all; the
        // off-platform modifier (Ctrl on macOS, Meta/Super on Windows/Linux) does not.
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let off_platform = Mods {
            ctrl: cfg!(target_os = "macos"),
            meta: !cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let _ = b.event(&mut s, &mut v, &Event::key(Key::Right), &g);
        let _ = b.event(
            &mut s,
            &mut v,
            &key(Key::Char('a'), off_platform, false),
            &g,
        );
        assert!(
            !s.selects_all(),
            "off-platform {off_platform:?} + A must not select all"
        );
        let _ = b.event(&mut s, &mut v, &key(Key::Char('a'), cmd, false), &g);
        assert!(
            s.selects_all(),
            "platform command {cmd:?} + A must select all"
        );
        let _ = b.event(&mut s, &mut v, &Event::Text("z"), &g);
        assert_eq!(s.draft(), Some("z"));
    }

    #[test]
    fn inline_edit_supports_clipboard_copy_cut_paste_and_cua_chords() {
        let (b, g) = (InlineEdit::new(), Geometry::default());
        let (mut s, mut v) = (InlineEditState::default(), "12.5".to_owned());
        let key = |k, mods| Event::Key {
            press: KeyPress { key: k, mods },
            ring: true,
        };
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let off_platform = Mods {
            ctrl: cfg!(target_os = "macos"),
            meta: !cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };

        // Open inline edit with all text selected.
        let _ = b.event(&mut s, &mut v, &key(Key::Enter, Mods::default()), &g);
        assert_eq!(s.draft(), Some("12.5"));
        assert!(s.selects_all());

        // Platform Command+C copies the buffer without modifying draft; off-platform does not.
        let flow = b.event(&mut s, &mut v, &key(Key::Char('c'), off_platform), &g);
        assert!(!flow.consumed);
        assert_eq!(s.take_clipboard(), None);
        let flow = b.event(&mut s, &mut v, &key(Key::Char('c'), cmd), &g);
        assert!(flow.consumed);
        assert_eq!(s.take_clipboard().as_deref(), Some("12.5"));
        assert_eq!(s.draft(), Some("12.5"));

        // Ctrl+Insert copies the buffer too.
        let flow = b.event(&mut s, &mut v, &key(Key::Insert, ctrl), &g);
        assert!(flow.consumed);
        assert_eq!(s.take_clipboard().as_deref(), Some("12.5"));

        // Platform Command+V and Shift+Insert request clipboard when no Event::Paste arrived yet,
        // and Event::Paste replaces the selection while stripping control characters.
        for (k, mods) in [(Key::Char('v'), cmd), (Key::Insert, shift)] {
            let flow = b.event(&mut s, &mut v, &key(k, mods), &g);
            assert!(flow.consumed);
            assert!(s.take_clipboard_request());
        }
        let flow = b.event(&mut s, &mut v, &Event::Paste("-6.25\r\n"), &g);
        assert!(flow.consumed);
        assert_eq!(s.draft(), Some("-6.25"));
        assert!(!s.selects_all());
        assert_eq!(s.caret(), 5);

        // Event::Paste when not all-selected inserts at caret.
        let _ = b.event(&mut s, &mut v, &Event::Paste(" dB"), &g);
        assert_eq!(s.draft(), Some("-6.25 dB"));

        // Platform Command+X cuts the buffer to clipboard and clears draft.
        let flow = b.event(&mut s, &mut v, &key(Key::Char('x'), cmd), &g);
        assert!(flow.consumed);
        assert_eq!(s.take_clipboard().as_deref(), Some("-6.25 dB"));
        assert_eq!(s.draft(), Some(""));

        // Paste back and test Shift+Delete (CUA Cut) + Cmd+X.
        let _ = b.event(&mut s, &mut v, &Event::Paste("440"), &g);
        assert_eq!(s.draft(), Some("440"));
        let flow = b.event(&mut s, &mut v, &key(Key::Delete, shift), &g);
        assert!(flow.consumed);
        assert_eq!(s.take_clipboard().as_deref(), Some("440"));
        assert_eq!(s.draft(), Some(""));

        let _ = b.event(&mut s, &mut v, &Event::Paste("880"), &g);
        let flow = b.event(&mut s, &mut v, &key(Key::Char('x'), cmd), &g);
        assert!(flow.consumed);
        assert_eq!(s.take_clipboard().as_deref(), Some("880"));
        assert_eq!(s.draft(), Some(""));
    }

    #[test]
    fn inline_edit_clipboard_roundtrips_through_cx_and_ui() {
        use morf::prelude::{A11y, Input, block};

        use crate::behavior::Cx;
        use crate::testing::Bench;

        let mut bench = Bench::new((160.0, 40.0));
        let mut text = "100 Hz".to_owned();
        let ctrl = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };

        let mut open_once = true;
        let run = |bench: &mut Bench, input: Input, text: &mut String, open_once: &mut bool| {
            bench.frame(input, &mut |ui| {
                let mut cx = Cx::new(ui);
                if std::mem::take(open_once) {
                    cx.open_edit("freq", text);
                }
                let _ = cx.run("freq", &InlineEdit::new(), text);
                block(120.0, 24.0)
                    .control(A11y::new("Frequency", "textbox"))
                    .id("freq")
            });
        };

        run(&mut bench, Input::default(), &mut text, &mut open_once);
        assert!(bench.ui.focused("freq"));

        // Unrelated clipboard_ready traffic without a pending paste request must not overwrite draft.
        run(
            &mut bench,
            Input {
                clipboard: Some("UNRELATED".into()),
                clipboard_ready: true,
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert_eq!(text, "100 Hz");

        // Ctrl+C writes OS clipboard via Ui::set_clipboard.
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('c'),
                    mods: ctrl,
                }],
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert_eq!(bench.clipboard.as_deref(), Some("100 Hz"));

        // Ctrl+V with synchronous clipboard_in replaces draft immediately without requesting again.
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('v'),
                    mods: ctrl,
                }],
                clipboard: Some("250 Hz".into()),
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert!(!bench.clipboard_requested);
        assert_eq!(text, "250 Hz");

        // Shift+Insert without immediate clipboard triggers request_clipboard; response pastes on next frame.
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Insert,
                    mods: shift,
                }],
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert!(bench.clipboard_requested);
        run(
            &mut bench,
            Input {
                clipboard: Some(" +".into()),
                clipboard_ready: true,
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert!(!bench.clipboard_requested);
        assert_eq!(text, "250 Hz +");

        // Ctrl+X copies full buffer and clears draft.
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: ctrl,
                }],
                ..Input::default()
            },
            &mut text,
            &mut open_once,
        );
        assert_eq!(bench.clipboard.as_deref(), Some("250 Hz +"));
        assert_eq!(text, "");
    }
}
