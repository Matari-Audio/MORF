//! Which keys an embedded editor keeps. The window answers each key from
//! [`KeyClaims`] at once; keys it does not keep go to the host.

use crate::{NativeKey, NativeMods};

/// The kind of field that holds the keyboard focus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FieldClaim {
    /// No field: only navigation and shortcuts are kept.
    #[default]
    None,
    /// A text field (a preset name): any typed text.
    Text,
    /// A value field: digits and `. , - +` only.
    Numeric,
}

/// The keys the editor keeps, published after each frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyClaims {
    pub field: FieldClaim,
    /// An element has keyboard-visible focus (reached by Tab or code).
    pub navigation: bool,
    /// Exact view shortcuts, as `View::claims_key` answered them.
    pub shortcuts: Vec<(NativeKey, NativeMods)>,
}

impl KeyClaims {
    /// Whether the editor wants any keyboard input (active text/numeric field,
    /// keyboard-visible focus, or any claimed view shortcuts).
    #[must_use]
    pub fn wants_any_key(&self) -> bool {
        self.field != FieldClaim::None || self.navigation || !self.shortcuts.is_empty()
    }

    /// Whether the editor keeps this press. `text` is the text it types, if any.
    #[must_use]
    pub fn claims(&self, key: NativeKey, text: &str, mods: NativeMods) -> bool {
        self.field_claims(key, text, mods)
            || self.navigation && is_navigation(key)
            || self.shortcuts.contains(&(key, mods))
    }

    fn field_claims(&self, key: NativeKey, text: &str, mods: NativeMods) -> bool {
        use NativeKey as K;
        if self.field == FieldClaim::None {
            return false;
        }
        let command = (mods.ctrl || mods.meta) && !mods.alt;
        let edit = matches!(
            key,
            K::Enter
                | K::Escape
                | K::Tab
                | K::Backspace
                | K::Delete
                | K::Left
                | K::Right
                | K::Up
                | K::Down
                | K::Home
                | K::End
        );
        let clipboard = command
            && matches!(key, K::Char(c) if matches!(c.to_ascii_lowercase(), 'a' | 'c' | 'v' | 'x' | 'y' | 'z'));
        if edit || clipboard {
            return true;
        }
        // AltGr arrives as Ctrl+Alt on Windows and still types text.
        if mods.meta || mods.ctrl && !mods.alt {
            return false;
        }
        let typed = match (text.is_empty(), key) {
            (false, _) => text.to_owned(),
            (true, K::Space) => " ".to_owned(),
            (true, K::Char(c)) => c.to_string(),
            _ => return false,
        };
        match self.field {
            FieldClaim::Text => true,
            FieldClaim::Numeric => typed
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+')),
            FieldClaim::None => false,
        }
    }
}

/// Keys a focused element acts on.
#[must_use]
pub const fn is_navigation(key: NativeKey) -> bool {
    use NativeKey as K;
    matches!(
        key,
        K::Space
            | K::Enter
            | K::Escape
            | K::Tab
            | K::Home
            | K::End
            | K::Left
            | K::Right
            | K::Up
            | K::Down
    )
}

/// Applies [`KeyClaims`] in a backend's key callback. A release goes where
/// its press went.
#[derive(Debug, Default)]
pub(crate) struct KeyGate {
    claims: KeyClaims,
    passed: Vec<NativeKey>,
    /// A host window sits behind this one. Until the editor publishes its
    /// claims, and in a window with no host, every key is kept.
    hosted: bool,
}

impl KeyGate {
    pub(crate) fn set(&mut self, claims: &KeyClaims, hosted: bool) {
        self.hosted = hosted;
        if self.claims != *claims {
            self.claims.clone_from(claims);
        }
    }

    /// Whether the editor currently claims any keyboard input (field focus, navigation, or shortcuts).
    #[cfg(any(target_os = "windows", test))]
    #[must_use]
    pub(crate) fn wants_any_key(&self) -> bool {
        self.claims.wants_any_key()
    }

    /// `true`: the editor keeps the key. `false`: the host gets it.
    pub(crate) fn admit(
        &mut self,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
    ) -> bool {
        if !self.hosted {
            return true;
        }
        let id = match key {
            NativeKey::Char(c) => NativeKey::Char(c.to_ascii_lowercase()),
            k => k,
        };
        let held = self.passed.iter().position(|k| *k == id);
        if !pressed {
            return held.map(|i| self.passed.swap_remove(i)).is_none();
        }
        let keep = self.claims.claims(key, text, mods);
        match (keep, held) {
            (true, Some(i)) => {
                self.passed.swap_remove(i);
            }
            (false, None) => self.passed.push(id),
            _ => {}
        }
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(ctrl: bool, shift: bool) -> NativeMods {
        NativeMods {
            ctrl,
            shift,
            ..NativeMods::default()
        }
    }

    #[test]
    fn each_focus_keeps_only_its_keys() {
        let none = mods(false, false);
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let numeric = KeyClaims {
            field: FieldClaim::Numeric,
            ..KeyClaims::default()
        };
        let nav = KeyClaims {
            navigation: true,
            ..KeyClaims::default()
        };
        let idle = KeyClaims {
            shortcuts: vec![(NativeKey::Escape, none)],
            ..KeyClaims::default()
        };
        let letters = [
            (NativeKey::Char('a'), "a"),
            (NativeKey::Char('Q'), "Q"),
            (NativeKey::Space, " "),
        ];
        let digits = [
            (NativeKey::Char('7'), "7"),
            (NativeKey::Unknown(0xBD), "-"),
            (NativeKey::Unknown(0xBE), "."),
        ];
        let host = [(NativeKey::Unknown(0x74), ""), (NativeKey::PageUp, "")];
        for (k, t) in letters.iter().chain(&digits) {
            assert!(text.claims(*k, t, none), "text keeps {t:?}");
        }
        for (k, t) in &digits {
            assert!(numeric.claims(*k, t, none), "numeric keeps {t:?}");
        }
        for (k, t) in &letters {
            assert!(!numeric.claims(*k, t, none), "numeric passes {t:?}");
        }
        for (k, t) in &host {
            assert!(
                !text.claims(*k, t, none) && !numeric.claims(*k, t, none),
                "{k:?} goes to the host"
            );
        }
        for c in [&text, &numeric] {
            assert!(
                c.claims(NativeKey::Backspace, "", none)
                    && c.claims(NativeKey::Char('v'), "", mods(true, false)),
                "editing and paste"
            );
            assert!(
                !c.claims(NativeKey::Char('s'), "", mods(true, false)),
                "Ctrl+S saves in the host"
            );
        }
        assert!(
            nav.claims(NativeKey::Left, "", none) && !nav.claims(NativeKey::Char('a'), "a", none)
        );
        assert!(
            idle.claims(NativeKey::Escape, "", none)
                && !idle.claims(NativeKey::Escape, "", mods(false, true))
                && !idle.claims(NativeKey::Space, " ", none)
        );
    }

    #[test]
    fn a_release_follows_its_press() {
        let none = NativeMods::default();
        let mut gate = KeyGate::default();
        assert!(
            gate.admit(NativeKey::Char('a'), "a", none, true),
            "no host yet: keep every key"
        );
        gate.set(&KeyClaims::default(), true);
        assert!(!gate.admit(NativeKey::Char('a'), "a", none, true));
        gate.set(
            &KeyClaims {
                field: FieldClaim::Text,
                ..KeyClaims::default()
            },
            true,
        );
        assert!(
            !gate.admit(NativeKey::Char('A'), "", none, false),
            "the release of a passed press is passed"
        );
        assert!(
            gate.admit(NativeKey::Char('a'), "a", none, true)
                && gate.admit(NativeKey::Char('a'), "", none, false)
        );
    }

    #[test]
    fn wants_any_key_tracks_field_navigation_and_shortcuts() {
        let mut gate = KeyGate::default();
        assert!(!KeyClaims::default().wants_any_key());
        assert!(!gate.wants_any_key());

        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        assert!(text.wants_any_key());
        gate.set(&text, true);
        assert!(gate.wants_any_key());

        let numeric = KeyClaims {
            field: FieldClaim::Numeric,
            ..KeyClaims::default()
        };
        assert!(numeric.wants_any_key());

        let nav = KeyClaims {
            navigation: true,
            ..KeyClaims::default()
        };
        assert!(nav.wants_any_key());

        let shortcut = KeyClaims {
            shortcuts: vec![(NativeKey::Space, NativeMods::default())],
            ..KeyClaims::default()
        };
        assert!(shortcut.wants_any_key());
        gate.set(&shortcut, true);
        assert!(gate.wants_any_key());

        gate.set(&KeyClaims::default(), true);
        assert!(!gate.wants_any_key());
    }
}
