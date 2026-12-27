//! One table of an editor's keyboard commands, read by the code that runs them and by
//! [`View::claims_key`](morf::host::View::claims_key). A key that is claimed is a key that acts.

use morf::prelude::{Key, Mods, Ui};

/// The modifiers a shortcut wants. `Command` uses `Cmd` on macOS and `Ctrl` on Windows/Linux,
/// off-platform `Ctrl`/`Meta` never match `Plain`/`Shift`/`AltShift`, and `Ctrl+Alt` (`AltGr`)
/// never matches a chord.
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
        self.matches_for_os(mods, cfg!(target_os = "macos"))
    }

    const fn matches_for_os(self, mods: Mods, is_macos: bool) -> bool {
        let command = mods.command_for_os(is_macos);
        let no_ctrl_or_meta = !mods.ctrl && !mods.meta;
        let off_platform_mod = if is_macos { mods.ctrl } else { mods.meta };
        // Ctrl or Cmd together with Alt is no command and not Alt alone either.
        let mixed = mods.alt && (mods.ctrl || mods.meta);
        match self {
            Self::Any => true,
            _ if mixed => false,
            Self::Plain => no_ctrl_or_meta && !mods.shift && !mods.alt,
            Self::Shift => no_ctrl_or_meta && mods.shift && !mods.alt,
            Self::Command => command && !off_platform_mod && !mods.shift && !mods.alt,
            Self::CommandShift => command && !off_platform_mod && mods.shift && !mods.alt,
            Self::AltShift => no_ctrl_or_meta && mods.shift && mods.alt,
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
/// let cmd = Mods {
///     ctrl: !cfg!(target_os = "macos"),
///     meta: cfg!(target_os = "macos"),
///     ..Mods::default()
/// };
/// assert_eq!(KEYS.command(Key::Char('z'), cmd), Some(Command::Undo));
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
        let off_platform_mod = if cfg!(target_os = "macos") {
            mods.ctrl
        } else {
            mods.meta
        };
        let command = mods.command() && !off_platform_mod;
        match key {
            Key::Char('z') if command && !mods.shift => Some(undo),
            Key::Char('z') if command || alt => Some(redo),
            Key::Char('y') if command => Some(redo),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_platform_ctrl_and_meta_never_match_plain_shift_or_alt_shift() {
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let meta = Mods {
            meta: true,
            ..Mods::default()
        };
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        };
        let meta_shift = Mods {
            meta: true,
            shift: true,
            ..Mods::default()
        };
        let ctrl_alt_shift = Mods {
            ctrl: true,
            alt: true,
            shift: true,
            ..Mods::default()
        };
        let meta_alt_shift = Mods {
            meta: true,
            alt: true,
            shift: true,
            ..Mods::default()
        };
        let ctrl_meta = Mods {
            ctrl: true,
            meta: true,
            ..Mods::default()
        };

        // macOS (is_macos = true): Ctrl+key is off-platform and must NEVER match Plain/Shift/AltShift/Command.
        assert!(!Chord::Plain.matches_for_os(ctrl, true));
        assert!(!Chord::Shift.matches_for_os(ctrl_shift, true));
        assert!(!Chord::AltShift.matches_for_os(ctrl_alt_shift, true));
        assert!(!Chord::Command.matches_for_os(ctrl, true));
        assert!(!Chord::CommandShift.matches_for_os(ctrl_shift, true));
        assert!(Chord::Command.matches_for_os(meta, true));
        assert!(Chord::CommandShift.matches_for_os(meta_shift, true));
        assert!(!Chord::Command.matches_for_os(ctrl_meta, true));

        // Windows/Linux (is_macos = false): Meta/Super+key is off-platform and must NEVER match Plain/Shift/AltShift/Command.
        assert!(!Chord::Plain.matches_for_os(meta, false));
        assert!(!Chord::Shift.matches_for_os(meta_shift, false));
        assert!(!Chord::AltShift.matches_for_os(meta_alt_shift, false));
        assert!(!Chord::Command.matches_for_os(meta, false));
        assert!(!Chord::CommandShift.matches_for_os(meta_shift, false));
        assert!(Chord::Command.matches_for_os(ctrl, false));
        assert!(Chord::CommandShift.matches_for_os(ctrl_shift, false));
        assert!(!Chord::Command.matches_for_os(ctrl_meta, false));

        // Genuine Plain / Shift / AltShift still match on both OSes.
        let plain = Mods::default();
        let shift = Mods {
            shift: true,
            ..plain
        };
        let alt_shift = Mods {
            alt: true,
            shift: true,
            ..plain
        };
        for is_macos in [true, false] {
            assert!(Chord::Plain.matches_for_os(plain, is_macos));
            assert!(Chord::Shift.matches_for_os(shift, is_macos));
            assert!(Chord::AltShift.matches_for_os(alt_shift, is_macos));
            assert!(Chord::Any.matches_for_os(ctrl, is_macos));
            assert!(Chord::Any.matches_for_os(meta, is_macos));
        }
    }

    #[test]
    fn shortcuts_reject_off_platform_modifier_on_plain_and_history_chords() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Cmd {
            Play,
            Undo,
            Redo,
        }
        const KEYS: Shortcuts<Cmd> =
            Shortcuts::new(&[(Key::Space, Chord::Plain, Cmd::Play)]).history(Cmd::Undo, Cmd::Redo);

        let off_platform = Mods {
            ctrl: cfg!(target_os = "macos"),
            meta: !cfg!(target_os = "macos"),
            ..Mods::default()
        };
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };

        assert_eq!(KEYS.command(Key::Space, Mods::default()), Some(Cmd::Play));
        assert_eq!(
            KEYS.command(Key::Space, off_platform),
            None,
            "off-platform Ctrl/Meta+Space must never match Chord::Plain"
        );
        assert_eq!(KEYS.command(Key::Char('z'), cmd), Some(Cmd::Undo));
        assert_eq!(KEYS.command(Key::Char('z'), off_platform), None);
    }
}
