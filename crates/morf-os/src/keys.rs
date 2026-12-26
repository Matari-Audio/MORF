//! Which keys an embedded editor keeps. The window answers each key from
//! [`KeyClaims`] at once; keys it does not keep go to the host.

use crate::{NativeKey, NativeMods};

/// Layout-independent US-ANSI physical key position derived from OS hardware scancodes.
///
/// Allows shortcuts and computer-keyboard MIDI mappings to follow physical key positions
/// across QWERTY, AZERTY, QWERTZ, and Dvorak layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalKey {
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Space,
    Enter,
    Escape,
    Backspace,
    Tab,
    Delete,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// Maps a Linux evdev keycode (Wayland `wl_keyboard::key`, or X11 `keycode - 8`) to a [`PhysicalKey`].
#[must_use]
pub const fn physical_key_from_evdev(evdev: u32) -> Option<PhysicalKey> {
    use PhysicalKey as P;
    match evdev {
        1 => Some(P::Escape),
        2 => Some(P::Digit1),
        3 => Some(P::Digit2),
        4 => Some(P::Digit3),
        5 => Some(P::Digit4),
        6 => Some(P::Digit5),
        7 => Some(P::Digit6),
        8 => Some(P::Digit7),
        9 => Some(P::Digit8),
        10 => Some(P::Digit9),
        11 => Some(P::Digit0),
        12 => Some(P::Minus),
        13 => Some(P::Equal),
        14 => Some(P::Backspace),
        15 => Some(P::Tab),
        16 => Some(P::KeyQ),
        17 => Some(P::KeyW),
        18 => Some(P::KeyE),
        19 => Some(P::KeyR),
        20 => Some(P::KeyT),
        21 => Some(P::KeyY),
        22 => Some(P::KeyU),
        23 => Some(P::KeyI),
        24 => Some(P::KeyO),
        25 => Some(P::KeyP),
        26 => Some(P::BracketLeft),
        27 => Some(P::BracketRight),
        28 => Some(P::Enter),
        30 => Some(P::KeyA),
        31 => Some(P::KeyS),
        32 => Some(P::KeyD),
        33 => Some(P::KeyF),
        34 => Some(P::KeyG),
        35 => Some(P::KeyH),
        36 => Some(P::KeyJ),
        37 => Some(P::KeyK),
        38 => Some(P::KeyL),
        39 => Some(P::Semicolon),
        40 => Some(P::Quote),
        41 => Some(P::Backquote),
        43 => Some(P::Backslash),
        44 => Some(P::KeyZ),
        45 => Some(P::KeyX),
        46 => Some(P::KeyC),
        47 => Some(P::KeyV),
        48 => Some(P::KeyB),
        49 => Some(P::KeyN),
        50 => Some(P::KeyM),
        51 => Some(P::Comma),
        52 => Some(P::Period),
        53 => Some(P::Slash),
        57 => Some(P::Space),
        59 => Some(P::F1),
        60 => Some(P::F2),
        61 => Some(P::F3),
        62 => Some(P::F4),
        63 => Some(P::F5),
        64 => Some(P::F6),
        65 => Some(P::F7),
        66 => Some(P::F8),
        67 => Some(P::F9),
        68 => Some(P::F10),
        87 => Some(P::F11),
        88 => Some(P::F12),
        102 => Some(P::Home),
        103 => Some(P::ArrowUp),
        104 => Some(P::PageUp),
        105 => Some(P::ArrowLeft),
        106 => Some(P::ArrowRight),
        107 => Some(P::End),
        108 => Some(P::ArrowDown),
        109 => Some(P::PageDown),
        111 => Some(P::Delete),
        _ => None,
    }
}

/// Maps a Win32 `WM_KEYDOWN` / `WM_KEYUP` `lParam` (PS/2 Set 1 scancode + extended flag) to a [`PhysicalKey`].
#[must_use]
pub const fn physical_key_from_win32_lparam(lparam: isize) -> Option<PhysicalKey> {
    use PhysicalKey as P;
    let scancode = ((lparam >> 16) & 0xFF) as u16;
    let extended = ((lparam >> 24) & 1) != 0;
    if extended {
        return match scancode {
            0x47 => Some(P::Home),
            0x48 => Some(P::ArrowUp),
            0x49 => Some(P::PageUp),
            0x4B => Some(P::ArrowLeft),
            0x4D => Some(P::ArrowRight),
            0x4F => Some(P::End),
            0x50 => Some(P::ArrowDown),
            0x51 => Some(P::PageDown),
            0x53 => Some(P::Delete),
            _ => None,
        };
    }
    match scancode {
        0x01 => Some(P::Escape),
        0x02 => Some(P::Digit1),
        0x03 => Some(P::Digit2),
        0x04 => Some(P::Digit3),
        0x05 => Some(P::Digit4),
        0x06 => Some(P::Digit5),
        0x07 => Some(P::Digit6),
        0x08 => Some(P::Digit7),
        0x09 => Some(P::Digit8),
        0x0A => Some(P::Digit9),
        0x0B => Some(P::Digit0),
        0x0C => Some(P::Minus),
        0x0D => Some(P::Equal),
        0x0E => Some(P::Backspace),
        0x0F => Some(P::Tab),
        0x10 => Some(P::KeyQ),
        0x11 => Some(P::KeyW),
        0x12 => Some(P::KeyE),
        0x13 => Some(P::KeyR),
        0x14 => Some(P::KeyT),
        0x15 => Some(P::KeyY),
        0x16 => Some(P::KeyU),
        0x17 => Some(P::KeyI),
        0x18 => Some(P::KeyO),
        0x19 => Some(P::KeyP),
        0x1A => Some(P::BracketLeft),
        0x1B => Some(P::BracketRight),
        0x1C => Some(P::Enter),
        0x1E => Some(P::KeyA),
        0x1F => Some(P::KeyS),
        0x20 => Some(P::KeyD),
        0x21 => Some(P::KeyF),
        0x22 => Some(P::KeyG),
        0x23 => Some(P::KeyH),
        0x24 => Some(P::KeyJ),
        0x25 => Some(P::KeyK),
        0x26 => Some(P::KeyL),
        0x27 => Some(P::Semicolon),
        0x28 => Some(P::Quote),
        0x29 => Some(P::Backquote),
        0x2B => Some(P::Backslash),
        0x2C => Some(P::KeyZ),
        0x2D => Some(P::KeyX),
        0x2E => Some(P::KeyC),
        0x2F => Some(P::KeyV),
        0x30 => Some(P::KeyB),
        0x31 => Some(P::KeyN),
        0x32 => Some(P::KeyM),
        0x33 => Some(P::Comma),
        0x34 => Some(P::Period),
        0x35 => Some(P::Slash),
        0x39 => Some(P::Space),
        0x3B => Some(P::F1),
        0x3C => Some(P::F2),
        0x3D => Some(P::F3),
        0x3E => Some(P::F4),
        0x3F => Some(P::F5),
        0x40 => Some(P::F6),
        0x41 => Some(P::F7),
        0x42 => Some(P::F8),
        0x43 => Some(P::F9),
        0x44 => Some(P::F10),
        0x57 => Some(P::F11),
        0x58 => Some(P::F12),
        _ => None,
    }
}

/// Maps a macOS Carbon virtual keycode (`NSEvent::keyCode`) to a [`PhysicalKey`].
#[must_use]
pub const fn physical_key_from_macos_keycode(keycode: u16) -> Option<PhysicalKey> {
    use PhysicalKey as P;
    match keycode {
        0x00 => Some(P::KeyA),
        0x01 => Some(P::KeyS),
        0x02 => Some(P::KeyD),
        0x03 => Some(P::KeyF),
        0x04 => Some(P::KeyH),
        0x05 => Some(P::KeyG),
        0x06 => Some(P::KeyZ),
        0x07 => Some(P::KeyX),
        0x08 => Some(P::KeyC),
        0x09 => Some(P::KeyV),
        0x0B => Some(P::KeyB),
        0x0C => Some(P::KeyQ),
        0x0D => Some(P::KeyW),
        0x0E => Some(P::KeyE),
        0x0F => Some(P::KeyR),
        0x10 => Some(P::KeyY),
        0x11 => Some(P::KeyT),
        0x12 => Some(P::Digit1),
        0x13 => Some(P::Digit2),
        0x14 => Some(P::Digit3),
        0x15 => Some(P::Digit4),
        0x16 => Some(P::Digit6),
        0x17 => Some(P::Digit5),
        0x18 => Some(P::Equal),
        0x19 => Some(P::Digit9),
        0x1A => Some(P::Digit7),
        0x1B => Some(P::Minus),
        0x1C => Some(P::Digit8),
        0x1D => Some(P::Digit0),
        0x1E => Some(P::BracketRight),
        0x1F => Some(P::KeyO),
        0x20 => Some(P::KeyU),
        0x21 => Some(P::BracketLeft),
        0x22 => Some(P::KeyI),
        0x23 => Some(P::KeyP),
        0x24 => Some(P::Enter),
        0x25 => Some(P::KeyL),
        0x26 => Some(P::KeyJ),
        0x27 => Some(P::Quote),
        0x28 => Some(P::KeyK),
        0x29 => Some(P::Semicolon),
        0x2A => Some(P::Backslash),
        0x2B => Some(P::Comma),
        0x2C => Some(P::Slash),
        0x2D => Some(P::KeyN),
        0x2E => Some(P::KeyM),
        0x2F => Some(P::Period),
        0x30 => Some(P::Tab),
        0x31 => Some(P::Space),
        0x32 => Some(P::Backquote),
        0x33 => Some(P::Backspace),
        0x35 => Some(P::Escape),
        0x60 => Some(P::F5),
        0x61 => Some(P::F6),
        0x62 => Some(P::F7),
        0x63 => Some(P::F3),
        0x64 => Some(P::F8),
        0x65 => Some(P::F9),
        0x67 => Some(P::F11),
        0x6D => Some(P::F10),
        0x6F => Some(P::F12),
        0x73 => Some(P::Home),
        0x74 => Some(P::PageUp),
        0x75 => Some(P::Delete),
        0x76 => Some(P::F4),
        0x77 => Some(P::End),
        0x78 => Some(P::F2),
        0x79 => Some(P::PageDown),
        0x7A => Some(P::F1),
        0x7B => Some(P::ArrowLeft),
        0x7C => Some(P::ArrowRight),
        0x7D => Some(P::ArrowDown),
        0x7E => Some(P::ArrowUp),
        _ => None,
    }
}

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
        match self.field {
            FieldClaim::Text => !text.is_empty() || matches!(key, K::Space | K::Char(_)),
            FieldClaim::Numeric => {
                let is_numeric_byte =
                    |b: u8| b.is_ascii_digit() || matches!(b, b'.' | b',' | b'-' | b'+');
                if !text.is_empty() {
                    let bytes = text.as_bytes();
                    let mut i = 0;
                    while i < bytes.len() {
                        if !is_numeric_byte(bytes[i]) {
                            return false;
                        }
                        i += 1;
                    }
                    true
                } else if let K::Char(c) = key {
                    c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+')
                } else {
                    false
                }
            }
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

/// Maximum simultaneous held physical keys tracked inline without heap allocation.
/// Exceeds USB HID 6KRO and 10-finger physical limits while keeping [`KeyGate`] compact.
const MAX_HELD_KEYS: usize = 32;

/// Identifier for a held key in [`KeyGate`]: prefers the OS physical keycode
/// when the backend supplies one, falling back to a case-folded [`NativeKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldKeyId {
    Physical(u32),
    Logical(NativeKey),
}

/// Zero-allocation inline set of currently held key identifiers.
struct HeldKeys {
    keys: [HeldKeyId; MAX_HELD_KEYS],
    len: usize,
}

impl Default for HeldKeys {
    fn default() -> Self {
        Self {
            keys: [HeldKeyId::Logical(NativeKey::Unknown(0)); MAX_HELD_KEYS],
            len: 0,
        }
    }
}

impl std::fmt::Debug for HeldKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl HeldKeys {
    fn as_slice(&self) -> &[HeldKeyId] {
        &self.keys[..self.len]
    }

    #[cfg(any(test, kani))]
    fn len(&self) -> usize {
        self.len
    }

    #[cfg(any(test, kani))]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn position(&self, id: HeldKeyId) -> Option<usize> {
        let mut i = 0;
        while i < self.len {
            if self.keys[i] == id {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    fn contains(&self, id: HeldKeyId) -> bool {
        self.position(id).is_some()
    }

    fn insert(&mut self, id: HeldKeyId) {
        if self.contains(id) {
            return;
        }
        if self.len == MAX_HELD_KEYS {
            // FIFO eviction: drop the oldest stale entry so the newest live key stays tracked.
            self.keys.copy_within(1.., 0);
            self.keys[MAX_HELD_KEYS - 1] = id;
        } else {
            self.keys[self.len] = id;
            self.len += 1;
        }
    }

    fn remove(&mut self, id: HeldKeyId) -> bool {
        if let Some(i) = self.position(id) {
            self.len -= 1;
            self.keys[i] = self.keys[self.len];
            true
        } else {
            false
        }
    }
}

/// Applies [`KeyClaims`] in a backend's key callback. A held key keeps the
/// press-time owner (editor or host) across auto-repeats and mid-hold claim
/// changes so its release always goes where its press went.
#[derive(Debug, Default)]
pub(crate) struct KeyGate {
    claims: KeyClaims,
    /// Normalized keys whose live press went to the host (`admit` returned `false`).
    /// Always empty when `!self.hosted` and disjoint from `admitted`.
    passed: HeldKeys,
    /// Normalized keys whose live press went to the editor (`admit` returned `true`).
    /// Always disjoint from `passed`.
    admitted: HeldKeys,
    /// A host window sits behind this one. Until the editor publishes its
    /// claims, and in a window with no host, every key is kept.
    hosted: bool,
}

impl KeyGate {
    /// Creates a gate already configured for an embedded window sitting over a host.
    #[must_use]
    pub(crate) fn new_hosted() -> Self {
        Self {
            hosted: true,
            ..Self::default()
        }
    }

    /// Clears all tracked held-key ownership (e.g. on window focus loss or leaving hosted mode).
    pub(crate) fn clear_held(&mut self) {
        self.passed.clear();
        self.admitted.clear();
    }

    /// Updates whether a host window sits behind this one.
    ///
    /// Leaving hosted mode (`hosted == false`) clears both `passed` and `admitted`
    /// so stale ownership entries cannot survive a `hosted: true -> false -> true` cycle.
    pub(crate) fn set_hosted(&mut self, hosted: bool) {
        if !hosted {
            self.clear_held();
        }
        self.hosted = hosted;
    }

    pub(crate) fn set(&mut self, claims: &KeyClaims, hosted: bool) {
        self.set_hosted(hosted);
        self.claims.field = claims.field;
        self.claims.navigation = claims.navigation;
        if !(self.claims.shortcuts.is_empty() && claims.shortcuts.is_empty())
            && self.claims.shortcuts != claims.shortcuts
        {
            self.claims.shortcuts.clone_from(&claims.shortcuts);
        }
    }

    /// Whether the editor currently accepts composed text input (standalone or focused text field).
    #[cfg(target_os = "linux")]
    #[must_use]
    pub(crate) fn accepts_text(&self) -> bool {
        !self.hosted || self.claims.field == FieldClaim::Text
    }

    /// Marks `physical_code` as editor-owned while a dead-key compose sequence is active
    /// so neither the dead-key press nor its release leaks to the host DAW.
    #[cfg(target_os = "linux")]
    pub(crate) fn admit_composing_code(&mut self, physical_code: u32) {
        if !self.hosted {
            return;
        }
        let id = HeldKeyId::Physical(physical_code);
        let _ = self.passed.remove(id);
        self.admitted.insert(id);
    }

    /// Whether the editor currently claims any keyboard input (field focus, navigation, or shortcuts).
    #[cfg(any(target_os = "windows", test))]
    #[must_use]
    pub(crate) fn wants_any_key(&self) -> bool {
        self.claims.wants_any_key()
    }

    fn key_id(key: NativeKey) -> NativeKey {
        match key {
            NativeKey::Char(c) if c.is_ascii() => NativeKey::Char(c.to_ascii_lowercase()),
            NativeKey::Char(c) => {
                let mut lower = c.to_lowercase();
                let folded = match (lower.next(), lower.next()) {
                    (Some(ch), None) => ch,
                    _ => c.to_ascii_lowercase(),
                };
                NativeKey::Char(folded)
            }
            k => k,
        }
    }

    /// `true`: the editor keeps the key. `false`: the host gets it.
    ///
    /// Treats `pressed == true` as a fresh press (`is_repeat = false`); backends
    /// with OS auto-repeat info should call [`Self::admit_key`] directly.
    #[cfg(any(test, kani))]
    pub(crate) fn admit(
        &mut self,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
    ) -> bool {
        self.admit_key(key, text, mods, pressed, false)
    }

    /// `true`: the editor keeps the key. `false`: the host gets it.
    ///
    /// Matches held/passed keys by case-folded logical [`NativeKey`]. Backends
    /// that receive a stable OS physical keycode (X11 keycode, Wayland evdev)
    /// should call [`Self::admit_key_with_code`] so modifier releases mid-hold
    /// (`Shift+1` -> `'!'` released as `'1'`) and non-Latin-1 key releases stay
    /// matched to their press-time owner.
    #[cfg(any(not(target_os = "linux"), test, kani))]
    pub(crate) fn admit_key(
        &mut self,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
        is_repeat: bool,
    ) -> bool {
        self.admit_key_with_code(None, key, text, mods, pressed, is_repeat)
    }

    /// `true`: the editor keeps the key. `false`: the host gets it.
    ///
    /// Tracks held/passed ownership by `physical_code` when `Some`, falling back
    /// to case-folded `key` when `None`.
    /// - On auto-repeat (`pressed && is_repeat`), preserves the press-time owner
    ///   even if focus, modifiers, or [`KeyClaims`] changed mid-hold.
    /// - On a fresh press (`pressed && !is_repeat`), always re-evaluates
    ///   [`KeyClaims`] and overwrites any stale entry left by a missed `KeyUp`.
    /// - On release (`!pressed`), routes to the press-time owner if tracked, or
    ///   falls back to current [`KeyClaims`].
    pub(crate) fn admit_key_with_code(
        &mut self,
        physical_code: Option<u32>,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
        is_repeat: bool,
    ) -> bool {
        if !self.hosted {
            return true;
        }
        let id = match physical_code {
            Some(code) => HeldKeyId::Physical(code),
            None => HeldKeyId::Logical(Self::key_id(key)),
        };
        if !pressed {
            if self.passed.remove(id) {
                return false;
            }
            if self.admitted.remove(id) {
                return true;
            }
            return self.claims.claims(key, text, mods);
        }
        if is_repeat {
            if self.passed.contains(id) {
                return false;
            }
            if self.admitted.contains(id) {
                return true;
            }
        }
        let keep = self.claims.claims(key, text, mods);
        if keep {
            let _ = self.passed.remove(id);
            self.admitted.insert(id);
        } else {
            let _ = self.admitted.remove(id);
            self.passed.insert(id);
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

    #[test]
    fn auto_repeat_never_steals_held_host_key_or_splits_release() {
        let none = NativeMods::default();
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::default();
        gate.set(&KeyClaims::default(), true);

        // Fresh press goes to the host while unclaimed.
        assert!(!gate.admit_key(NativeKey::Char('a'), "a", none, true, false));
        // Focus enters a text field mid-hold.
        gate.set(&text, true);
        // Auto-repeat MUST stay with the host (even across Shift case change).
        assert!(
            !gate.admit_key(NativeKey::Char('a'), "a", none, true, true),
            "auto-repeat must not steal a held host key"
        );
        assert!(
            !gate.admit_key(NativeKey::Char('A'), "A", mods(false, true), true, true),
            "shifted auto-repeat must stay with the host"
        );
        assert_eq!(
            gate.passed.len(),
            1,
            "auto-repeat must not duplicate held keys"
        );
        assert!(gate.admitted.is_empty());
        // Release MUST still go to the host so no DAW key/note gets stuck.
        assert!(
            !gate.admit_key(NativeKey::Char('A'), "", none, false, false),
            "release must match press owner (host)"
        );
        assert!(gate.passed.is_empty());
        // Fresh press now goes to the editor, and stays with editor across focus loss.
        assert!(gate.admit_key(NativeKey::Char('a'), "a", none, true, false));
        gate.set(&KeyClaims::default(), true);
        assert!(
            gate.admit_key(NativeKey::Char('a'), "a", none, true, true),
            "auto-repeat must not split an editor-owned key to the host"
        );
        assert_eq!(gate.admitted.len(), 1);
        assert!(gate.passed.is_empty());
        assert!(
            gate.admit_key(NativeKey::Char('A'), "", none, false, false),
            "release must match press owner (editor)"
        );
        assert!(gate.admitted.is_empty());
    }

    #[test]
    fn fresh_press_recovers_after_missed_keyup_and_clear_held_resets_state() {
        let none = NativeMods::default();
        let meta = NativeMods {
            meta: true,
            ..NativeMods::default()
        };
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::new_hosted();

        // Simulate macOS Cmd+S where performKeyEquivalent suppresses KeyUp('s').
        assert!(!gate.admit(NativeKey::Char('s'), "s", meta, true));
        assert_eq!(gate.passed.len(), 1);

        // User focuses a text field and types a fresh 's': MUST be admitted, not dropped!
        gate.set(&text, true);
        assert!(
            gate.admit(NativeKey::Char('s'), "s", none, true),
            "fresh press must overwrite stale passed entry from missed KeyUp"
        );
        assert!(gate.passed.is_empty());
        assert_eq!(gate.admitted.len(), 1);

        // Simulate Cmd+C where KeyUp('c') is suppressed while in a text field.
        assert!(gate.admit(NativeKey::Char('c'), "c", meta, true));
        // User blurs the text field and presses fresh 'c' for a DAW shortcut.
        gate.set(&KeyClaims::default(), true);
        assert!(
            !gate.admit(NativeKey::Char('c'), "c", none, true),
            "fresh press must overwrite stale admitted entry after blur"
        );
        assert_eq!(gate.passed.len(), 1);

        // Focus loss clears all tracked held keys.
        gate.clear_held();
        assert!(gate.passed.is_empty() && gate.admitted.is_empty());
    }

    #[test]
    fn hosted_transition_clears_stale_passed_keys() {
        let none = NativeMods::default();
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::default();
        gate.set(&KeyClaims::default(), true);

        // Press goes to the host.
        assert!(!gate.admit(NativeKey::Char('z'), "z", none, true));
        // Transition to unhosted (no host behind window): passed state clears.
        gate.set(&KeyClaims::default(), false);
        assert!(
            gate.passed.is_empty(),
            "detaching host must clear stale passed keys"
        );
        // Release while unhosted goes to editor.
        assert!(gate.admit(NativeKey::Char('z'), "", none, false));
        // Re-entering hosted mode with a text field active must not see stale passed entries.
        gate.set(&text, true);
        assert!(
            gate.admit(NativeKey::Char('z'), "", none, false),
            "stale passed entry must not survive hosted true -> false -> true"
        );
        assert!(gate.passed.is_empty() && gate.admitted.is_empty());
    }

    #[test]
    fn new_hosted_and_set_hosted_manage_ownership_lifecycle() {
        let none = NativeMods::default();
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::new_hosted();
        // Hosted from creation: unclaimed key immediately goes to the host.
        assert!(!gate.admit(NativeKey::Char('k'), "k", none, true));
        gate.set(&text, true);
        assert!(gate.admit(NativeKey::Char('x'), "x", none, true));
        assert_eq!(gate.passed.len(), 1);
        assert_eq!(gate.admitted.len(), 1);

        // Detaching from host clears both passed and admitted sets.
        gate.set_hosted(false);
        assert!(gate.passed.is_empty());
        assert!(gate.admitted.is_empty());
        assert!(gate.admit(NativeKey::Char('k'), "k", none, true));
        assert!(gate.passed.is_empty() && gate.admitted.is_empty());

        // Re-entering hosted mode (with text field still active) starts clean.
        gate.set_hosted(true);
        assert!(gate.admit(NativeKey::Char('k'), "", none, false));
        assert!(gate.passed.is_empty() && gate.admitted.is_empty());
    }

    #[test]
    fn unicode_single_scalar_case_folding_matches_press_and_release() {
        let none = NativeMods::default();
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::new_hosted();

        for (upper, lower) in [('Ä', 'ä'), ('É', 'é')] {
            gate.set(&KeyClaims::default(), true);
            assert!(!gate.admit_key(NativeKey::Char(lower), "", none, true, false));
            gate.set(&text, true);
            assert!(
                !gate.admit_key(NativeKey::Char(upper), "", mods(false, true), true, true),
                "auto-repeat of {upper} must match held {lower}"
            );
            assert!(
                !gate.admit_key(NativeKey::Char(upper), "", none, false, false),
                "release of {upper} must match held {lower}"
            );
            assert!(gate.passed.is_empty());
        }
        // Multi-scalar lowercase ('İ' -> "i\u{0307}") falls back cleanly without panicking.
        gate.set(&KeyClaims::default(), true);
        assert!(!gate.admit_key(NativeKey::Char('İ'), "İ", none, true, false));
        assert!(!gate.admit_key(NativeKey::Char('İ'), "", none, false, false));
        assert!(gate.passed.is_empty());
    }

    #[test]
    fn held_keys_fifo_evicts_oldest_on_overflow() {
        let none = NativeMods::default();
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::new_hosted();
        // Press MAX_HELD_KEYS + 3 distinct unclaimed keys without releasing.
        for code in 0..(MAX_HELD_KEYS as u32 + 3) {
            assert!(!gate.admit_key(NativeKey::Unknown(code), "", none, true, false));
        }
        assert_eq!(gate.passed.len(), MAX_HELD_KEYS);
        // Oldest 3 keys (0, 1, 2) were evicted; newest live keys remain tracked.
        gate.set(&text, true);
        for evicted in 0..3u32 {
            assert!(
                !gate
                    .passed
                    .contains(HeldKeyId::Logical(NativeKey::Unknown(evicted)))
            );
        }
        for live in 3..(MAX_HELD_KEYS as u32 + 3) {
            assert!(
                !gate.admit_key(NativeKey::Unknown(live), "", none, true, true),
                "live key {live} must remain host-owned across repeat"
            );
            assert!(
                !gate.admit_key(NativeKey::Unknown(live), "", none, false, false),
                "live key {live} must release to host"
            );
        }
        assert!(gate.passed.is_empty());
    }

    #[test]
    fn physical_keycode_matches_shift_released_before_key_and_non_latin_release() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = KeyClaims {
            field: FieldClaim::Text,
            ..KeyClaims::default()
        };
        let mut gate = KeyGate::new_hosted();

        // Case 1: Shift+1 ('!') admitted in text field, then Shift released + field blurred,
        // then physical key 10 released as '1'. Must stay editor-owned and drain cleanly.
        gate.set(&text, true);
        assert!(gate.admit_key_with_code(Some(10), NativeKey::Char('!'), "!", shift, true, false));
        gate.set(&KeyClaims::default(), true);
        assert!(
            gate.admit_key_with_code(Some(10), NativeKey::Char('1'), "", none, false, false),
            "release of shifted key after Shift-up must match physical keycode and not forward stray release to host"
        );
        assert!(gate.admitted.is_empty());
        assert!(gate.passed.is_empty());

        // Case 2: Shift+1 passed to host when idle, then text field gains focus mid-hold,
        // then Shift released and key released as '1'. Release must still go to host.
        gate.set(&KeyClaims::default(), true);
        assert!(!gate.admit_key_with_code(Some(10), NativeKey::Char('!'), "!", shift, true, false));
        gate.set(&text, true);
        assert!(
            !gate.admit_key_with_code(Some(10), NativeKey::Char('1'), "", none, true, true),
            "auto-repeat after Shift-up must stay host-owned by physical keycode"
        );
        assert!(
            !gate.admit_key_with_code(Some(10), NativeKey::Char('1'), "", none, false, false),
            "release after Shift-up must stay host-owned and drain passed set"
        );
        assert!(gate.admitted.is_empty());
        assert!(gate.passed.is_empty());

        // Case 3: Cyrillic/Greek/Euro press resolved to Char('а'), release falls back to Unknown(0x06C1).
        // Physical keycode 38 must match press and release without leaking.
        gate.set(&text, true);
        assert!(gate.admit_key_with_code(Some(38), NativeKey::Char('а'), "а", none, true, false));
        gate.set(&KeyClaims::default(), true);
        assert!(
            gate.admit_key_with_code(Some(38), NativeKey::Unknown(0x06C1), "", none, false, false),
            "Cyrillic KeyRelease with raw keysym must match admitted press by physical keycode"
        );
        assert!(gate.admitted.is_empty());
        assert!(gate.passed.is_empty());
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn any_mods() -> NativeMods {
        NativeMods {
            shift: kani::any(),
            ctrl: kani::any(),
            alt: kani::any(),
            meta: kani::any(),
        }
    }

    fn any_field() -> FieldClaim {
        if kani::any() {
            FieldClaim::None
        } else if kani::any() {
            FieldClaim::Text
        } else {
            FieldClaim::Numeric
        }
    }

    fn any_native_key() -> NativeKey {
        match kani::any::<u8>() % 18 {
            0 => NativeKey::Char(kani::any::<char>()),
            1 => NativeKey::Enter,
            2 => NativeKey::Escape,
            3 => NativeKey::Backspace,
            4 => NativeKey::Delete,
            5 => NativeKey::Insert,
            6 => NativeKey::Tab,
            7 => NativeKey::Left,
            8 => NativeKey::Right,
            9 => NativeKey::Up,
            10 => NativeKey::Down,
            11 => NativeKey::Home,
            12 => NativeKey::End,
            13 => NativeKey::PageUp,
            14 => NativeKey::PageDown,
            15 => NativeKey::Space,
            16 => NativeKey::F((kani::any::<u8>() % 12) + 1),
            _ => NativeKey::Unknown(kani::any::<u32>()),
        }
    }

    fn slot_key(slot: usize, upper: bool) -> (NativeKey, &'static str) {
        match slot {
            0 => {
                if upper {
                    (NativeKey::Char('A'), "A")
                } else {
                    (NativeKey::Char('a'), "a")
                }
            }
            1 => (NativeKey::Char('7'), "7"),
            _ => (NativeKey::Space, " "),
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Owner {
        None,
        Editor,
        Host,
    }

    fn count_slots(vec: &[HeldKeyId]) -> [usize; 3] {
        let mut counts = [0usize; 3];
        for &k in vec {
            if k == HeldKeyId::Logical(NativeKey::Char('a')) {
                counts[0] += 1;
            } else if k == HeldKeyId::Logical(NativeKey::Char('7')) {
                counts[1] += 1;
            } else if k == HeldKeyId::Logical(NativeKey::Space) {
                counts[2] += 1;
            } else {
                assert!(false);
            }
        }
        counts
    }

    fn assert_gate_matches_oracle(gate: &KeyGate, owners: &[Owner; 3]) {
        if !gate.hosted {
            assert!(gate.passed.is_empty());
            assert!(gate.admitted.is_empty());
        }
        let passed_counts = count_slots(gate.passed.as_slice());
        let admitted_counts = count_slots(gate.admitted.as_slice());
        for slot in 0..3 {
            assert!(passed_counts[slot] == usize::from(owners[slot] == Owner::Host));
            assert!(admitted_counts[slot] == usize::from(owners[slot] == Owner::Editor));
        }
        assert!(gate.passed.len() == passed_counts[0] + passed_counts[1] + passed_counts[2]);
        assert!(
            gate.admitted.len() == admitted_counts[0] + admitted_counts[1] + admitted_counts[2]
        );
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn prove_keygate_every_keyup_matches_keydown_owner() {
        let start_hosted: bool = kani::any();
        let mut gate = if start_hosted {
            KeyGate::new_hosted()
        } else {
            KeyGate::default()
        };
        let mut current_claims = KeyClaims::default();
        let mut owners = [Owner::None; 3];
        let mut hosted_state = start_hosted;

        for _ in 0..4 {
            let op = kani::any::<u8>() & 3;
            if op == 0 {
                current_claims.field = any_field();
                current_claims.navigation = kani::any();
                let new_hosted: bool = kani::any();
                gate.set(&current_claims, new_hosted);
                hosted_state = new_hosted;
                if !new_hosted {
                    assert!(gate.passed.is_empty());
                    assert!(gate.admitted.is_empty());
                    owners = [Owner::None; 3];
                }
            } else if op == 1 {
                // Focus loss / explicit held-key reset.
                gate.clear_held();
                owners = [Owner::None; 3];
                assert!(gate.passed.is_empty());
                assert!(gate.admitted.is_empty());
            } else {
                let slot = if kani::any() {
                    0
                } else if kani::any() {
                    1
                } else {
                    2
                };
                let upper: bool = kani::any();
                let pressed: bool = kani::any();
                let is_repeat: bool = kani::any();
                let mods = any_mods();
                let (key, text) = slot_key(slot, upper);
                let text = if pressed { text } else { "" };

                let kept = gate.admit_key(key, text, mods, pressed, is_repeat);
                if !hosted_state {
                    assert!(kept);
                } else if pressed {
                    if is_repeat && owners[slot] != Owner::None {
                        match owners[slot] {
                            Owner::Editor => assert!(kept),
                            Owner::Host => assert!(!kept),
                            Owner::None => unreachable!(),
                        }
                    } else {
                        // Fresh press (including recovery after a missed KeyUp) or repeat of
                        // an untracked key MUST obey current KeyClaims and update ownership.
                        let want = current_claims.claims(key, text, mods);
                        assert!(kept == want);
                        owners[slot] = if kept { Owner::Editor } else { Owner::Host };
                    }
                } else {
                    match owners[slot] {
                        Owner::Editor => {
                            assert!(kept);
                            owners[slot] = Owner::None;
                        }
                        Owner::Host => {
                            assert!(!kept);
                            owners[slot] = Owner::None;
                        }
                        Owner::None => {
                            assert!(kept == current_claims.claims(key, text, mods));
                        }
                    }
                }
            }
        }

        assert_gate_matches_oracle(&gate, &owners);

        // Release every physical key (with arbitrary case shift) and verify
        // every KeyUp matches its live KeyDown owner and drains all tracking sets.
        for slot in 0..3 {
            let (key, _) = slot_key(slot, kani::any());
            let mods = any_mods();
            let kept = gate.admit_key(key, "", mods, false, false);
            if !hosted_state {
                assert!(kept);
            } else {
                match owners[slot] {
                    Owner::Editor => assert!(kept),
                    Owner::Host => assert!(!kept),
                    Owner::None => assert!(kept == current_claims.claims(key, "", mods)),
                }
            }
            owners[slot] = Owner::None;
        }

        assert_gate_matches_oracle(&gate, &owners);
        assert!(gate.passed.is_empty());
        assert!(gate.admitted.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(12)]
    fn prove_shortcuts_claim_exact_key_and_mods_and_gate_preserves_owner() {
        // Use representative shortcut keys including ASCII/Unicode letters and non-char keys.
        let shortcut_key = match kani::any::<u8>() % 5 {
            0 => NativeKey::Char('k'),
            1 => NativeKey::Char('Ä'),
            2 => NativeKey::Escape,
            3 => NativeKey::Space,
            _ => NativeKey::Unknown(kani::any::<u32>()),
        };
        let shortcut_mods = any_mods();
        let claims = KeyClaims {
            field: FieldClaim::None,
            navigation: false,
            shortcuts: vec![(shortcut_key, shortcut_mods)],
        };

        let key = match kani::any::<u8>() % 6 {
            0 => NativeKey::Char('k'),
            1 => NativeKey::Char('K'),
            2 => NativeKey::Char('ä'),
            3 => NativeKey::Char('Ä'),
            4 => NativeKey::Escape,
            _ => NativeKey::Space,
        };
        let mods = any_mods();

        let exact_match = key == shortcut_key && mods == shortcut_mods;
        assert!(claims.claims(key, "", mods) == exact_match);

        let mut gate = KeyGate::new_hosted();
        gate.set(&claims, true);
        let kept_down = gate.admit_key(key, "", mods, true, false);
        assert!(kept_down == exact_match);

        // Clear shortcuts mid-hold: repeat and release MUST preserve press-time owner.
        gate.set(&KeyClaims::default(), true);
        let kept_repeat = gate.admit_key(key, "", mods, true, true);
        assert!(kept_repeat == kept_down);
        let kept_up = gate.admit_key(key, "", mods, false, false);
        assert!(kept_up == kept_down);
        assert!(gate.passed.is_empty());
        assert!(gate.admitted.is_empty());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn prove_numeric_field_never_steals_host_keys() {
        let key = any_native_key();
        let has_text: bool = kani::any();
        let text_char: char = kani::any();
        let mut utf8_buf = [0u8; 4];
        let text: &str = if has_text {
            text_char.encode_utf8(&mut utf8_buf)
        } else {
            ""
        };
        let mods = any_mods();

        let claims = KeyClaims {
            field: FieldClaim::Numeric,
            navigation: false,
            shortcuts: Vec::new(),
        };
        let claimed = claims.claims(key, text, mods);

        let is_edit = matches!(
            key,
            NativeKey::Enter
                | NativeKey::Escape
                | NativeKey::Tab
                | NativeKey::Backspace
                | NativeKey::Delete
                | NativeKey::Left
                | NativeKey::Right
                | NativeKey::Up
                | NativeKey::Down
                | NativeKey::Home
                | NativeKey::End
        );
        let is_clipboard_or_undo = (mods.ctrl || mods.meta)
            && !mods.alt
            && matches!(
                key,
                NativeKey::Char(
                    'a' | 'A' | 'c' | 'C' | 'v' | 'V' | 'x' | 'X' | 'y' | 'Y' | 'z' | 'Z'
                )
            );
        let is_numeric_char = |c: char| matches!(c, '0'..='9' | '.' | ',' | '-' | '+');
        let is_numeric_typed = !mods.meta
            && !(mods.ctrl && !mods.alt)
            && if has_text {
                is_numeric_char(text_char)
            } else {
                matches!(key, NativeKey::Char(c) if is_numeric_char(c))
            };

        assert!(claimed == (is_edit || is_clipboard_or_undo || is_numeric_typed));

        if !is_edit && !is_clipboard_or_undo && !is_numeric_typed {
            assert!(!claimed);
        }
        if matches!(
            key,
            NativeKey::Space | NativeKey::PageUp | NativeKey::PageDown
        ) && (!has_text || !is_numeric_char(text_char))
        {
            assert!(!claimed);
        }
        if (mods.meta || (mods.ctrl && !mods.alt)) && !is_edit && !is_clipboard_or_undo {
            assert!(!claimed);
        }
    }
}
