//! One table of an editor's keyboard commands, read by the code that runs them and by
//! [`View::claims_key`](morf::host::View::claims_key). A key that is claimed is a key that acts.

use morf::prelude::{Key, Mods, Ui};

/// The modifiers a shortcut wants. Ctrl and Cmd are the same. Ctrl+Alt is `AltGr`, which types
/// text, so no chord matches it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chord {
    /// The key alone.
    Plain,
    Shift,
    Command,
    CommandShift,
    AltShift,
    /// Whatever is held: for Escape.
    Any,
}

impl Chord {
    fn matches(self, mods: Mods) -> bool {
        let command = mods.command();
        let held = (command, mods.shift, mods.alt);
        // Ctrl or Cmd together with Alt is no command and not Alt alone either.
        let mixed = mods.alt && (mods.ctrl || mods.meta);
        match self {
            Self::Any => true,
            _ if mixed => false,
            Self::Plain => held == (false, false, false),
            Self::Shift => held == (false, true, false),
            Self::Command => held == (true, false, false),
            Self::CommandShift => held == (true, true, false),
            Self::AltShift => held == (false, true, true),
        }
    }
}

/// An editor's shortcuts: its own rows, and the undo keys every plugin shares.
///
/// ```
/// use morf::prelude::{Key, Mods};
/// use morf_kit_shell::{Chord, Shortcuts};
/// #[derive(Clone, Copy, PartialEq, Debug)]
/// enum Command { Undo, Redo, Save }
/// const KEYS: Shortcuts<Command> =
///     Shortcuts::new(&[(Key::Char('s'), Chord::Command, Command::Save)])
///         .history(Command::Undo, Command::Redo);
/// let ctrl = Mods { ctrl: true, ..Mods::default() };
/// assert_eq!(KEYS.command(Key::Char('z'), ctrl), Some(Command::Undo));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Shortcuts<C: 'static> {
    rows: &'static [(Key, Chord, C)],
    history: Option<(C, C)>,
}

impl<C: Copy> Shortcuts<C> {
    /// Letters match in either case. The first row that fits wins.
    #[must_use]
    pub const fn new(rows: &'static [(Key, Chord, C)]) -> Self {
        Self {
            rows,
            history: None,
        }
    }

    /// Adds undo on Command+Z, and redo on Command+Shift+Z, Command+Y and Alt+Z. A row of the
    /// table goes first.
    #[must_use]
    pub const fn history(mut self, undo: C, redo: C) -> Self {
        self.history = Some((undo, redo));
        self
    }

    /// What this key does: the answer for `claims_key`.
    #[must_use]
    pub fn command(&self, key: Key, mods: Mods) -> Option<C> {
        let key = match key {
            Key::Char(c) => Key::Char(c.to_ascii_lowercase()),
            key => key,
        };
        if let Some((.., command)) = self
            .rows
            .iter()
            .find(|(row, chord, _)| *row == key && chord.matches(mods))
        {
            return Some(*command);
        }
        let (undo, redo) = self.history?;
        let alt = mods.alt && !mods.ctrl && !mods.meta;
        match key {
            Key::Char('z') if mods.command() && !mods.shift => Some(undo),
            Key::Char('z') if mods.command() || alt => Some(redo),
            Key::Char('y') if mods.command() => Some(redo),
            _ => None,
        }
    }

    /// The commands pressed this frame, in order. None while a text field has the focus.
    #[must_use]
    pub fn pressed(&self, ui: &Ui) -> Vec<C> {
        ui.shortcuts()
            .iter()
            .filter_map(|press| self.command(press.key, press.mods))
            .collect()
    }
}
