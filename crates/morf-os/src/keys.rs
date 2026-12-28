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
    Insert,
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
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadDecimal,
    NumpadAdd,
    NumpadSubtract,
    NumpadMultiply,
    NumpadDivide,
    NumpadEnter,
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
        55 => Some(P::NumpadMultiply),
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
        71 => Some(P::Numpad7),
        72 => Some(P::Numpad8),
        73 => Some(P::Numpad9),
        74 => Some(P::NumpadSubtract),
        75 => Some(P::Numpad4),
        76 => Some(P::Numpad5),
        77 => Some(P::Numpad6),
        78 => Some(P::NumpadAdd),
        79 => Some(P::Numpad1),
        80 => Some(P::Numpad2),
        81 => Some(P::Numpad3),
        82 => Some(P::Numpad0),
        83 => Some(P::NumpadDecimal),
        87 => Some(P::F11),
        88 => Some(P::F12),
        96 => Some(P::NumpadEnter),
        98 => Some(P::NumpadDivide),
        102 => Some(P::Home),
        103 => Some(P::ArrowUp),
        104 => Some(P::PageUp),
        105 => Some(P::ArrowLeft),
        106 => Some(P::ArrowRight),
        107 => Some(P::End),
        108 => Some(P::ArrowDown),
        109 => Some(P::PageDown),
        110 => Some(P::Insert),
        111 => Some(P::Delete),
        _ => None,
    }
}

/// Extracts a stable Win32 physical key code `(scancode | (extended << 8))` from a
/// `WM_KEYDOWN` / `WM_KEYUP` `lParam`, returning `None` for injected synthetic keys (`scancode == 0`).
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(crate) const fn win32_physical_code(lparam: isize) -> Option<u32> {
    let scancode = ((lparam >> 16) & 0xFF) as u32;
    if scancode == 0 {
        None
    } else {
        Some(((lparam >> 16) & 0x1FF) as u32)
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
            0x1C => Some(P::NumpadEnter),
            0x35 => Some(P::NumpadDivide),
            0x47 => Some(P::Home),
            0x48 => Some(P::ArrowUp),
            0x49 => Some(P::PageUp),
            0x4B => Some(P::ArrowLeft),
            0x4D => Some(P::ArrowRight),
            0x4F => Some(P::End),
            0x50 => Some(P::ArrowDown),
            0x51 => Some(P::PageDown),
            0x52 => Some(P::Insert),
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
        0x37 => Some(P::NumpadMultiply),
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
        0x47 => Some(P::Numpad7),
        0x48 => Some(P::Numpad8),
        0x49 => Some(P::Numpad9),
        0x4A => Some(P::NumpadSubtract),
        0x4B => Some(P::Numpad4),
        0x4C => Some(P::Numpad5),
        0x4D => Some(P::Numpad6),
        0x4E => Some(P::NumpadAdd),
        0x4F => Some(P::Numpad1),
        0x50 => Some(P::Numpad2),
        0x51 => Some(P::Numpad3),
        0x52 => Some(P::Numpad0),
        0x53 => Some(P::NumpadDecimal),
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
        0x41 => Some(P::NumpadDecimal),
        0x43 => Some(P::NumpadMultiply),
        0x45 => Some(P::NumpadAdd),
        0x4B => Some(P::NumpadDivide),
        0x4C => Some(P::NumpadEnter),
        0x4E => Some(P::NumpadSubtract),
        0x52 => Some(P::Numpad0),
        0x53 => Some(P::Numpad1),
        0x54 => Some(P::Numpad2),
        0x55 => Some(P::Numpad3),
        0x56 => Some(P::Numpad4),
        0x57 => Some(P::Numpad5),
        0x58 => Some(P::Numpad6),
        0x59 => Some(P::Numpad7),
        0x5B => Some(P::Numpad8),
        0x5C => Some(P::Numpad9),
        0x60 => Some(P::F5),
        0x61 => Some(P::F6),
        0x62 => Some(P::F7),
        0x63 => Some(P::F3),
        0x64 => Some(P::F8),
        0x65 => Some(P::F9),
        0x67 => Some(P::F11),
        0x6D => Some(P::F10),
        0x6F => Some(P::F12),
        0x72 => Some(P::Insert),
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

/// Returns `true` if `b` is an ASCII byte accepted inside a [`FieldClaim::Numeric`] audio
/// parameter value: digits, numeric punctuation (`. , - + %`), and case-insensitive audio unit /
/// infinity suffixes (`k`, `m`, `s`, `d`, `b`, `i`, `n`, `f`, `h`, `z` for `2.5k`, `50ms`,
/// `12dB`, `440Hz`, `100%`, `-inf`).
#[inline]
#[must_use]
pub const fn is_numeric_field_byte(b: u8) -> bool {
    b.is_ascii_digit()
        || matches!(
            b.to_ascii_lowercase(),
            b'.' | b','
                | b'-'
                | b'+'
                | b'%'
                | b'k'
                | b'm'
                | b's'
                | b'd'
                | b'b'
                | b'i'
                | b'n'
                | b'f'
                | b'h'
                | b'z'
        )
}

/// Character form of [`is_numeric_field_byte`].
#[inline]
#[must_use]
pub const fn is_numeric_field_char(c: char) -> bool {
    c.is_ascii() && is_numeric_field_byte(c as u8)
}

/// The kind of field that holds the keyboard focus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FieldClaim {
    /// No field: only navigation and shortcuts are kept.
    #[default]
    None,
    /// A text field (a preset name): any typed text.
    Text,
    /// A value field: digits, numeric punctuation (`. , - + %`), and audio unit suffixes
    /// (`k`, `m`, `s`, `d`, `b`, `i`, `n`, `f`, `h`, `z`).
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
        self.field_claims_for_os(key, text, mods, cfg!(target_os = "macos"))
    }

    fn field_claims_for_os(
        &self,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        is_macos: bool,
    ) -> bool {
        use NativeKey as K;
        if self.field == FieldClaim::None {
            return false;
        }
        let command = mods.command_for_os(is_macos);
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
        let cua_clipboard = matches!(key, K::Insert)
            && ((mods.shift && !mods.ctrl && !mods.alt && !mods.meta)
                || (mods.ctrl && !mods.shift && !mods.alt && !mods.meta));
        if edit || clipboard || cua_clipboard {
            return true;
        }
        // AltGr arrives as Ctrl+Alt on Windows and still types text.
        if mods.meta || mods.ctrl && !mods.alt {
            return false;
        }
        match self.field {
            FieldClaim::Text => !text.is_empty() || matches!(key, K::Space | K::Char(_)),
            FieldClaim::Numeric => {
                // Plain Alt without Ctrl is a host/OS menu mnemonic (e.g. Alt+F, Alt+S, Alt+M,
                // Alt+H) and must never be swallowed by audio unit suffix claims. Under legacy
                // Ctrl+Alt (host-forwarded AltGr), only non-empty numeric text is admitted.
                if mods.alt && !mods.ctrl {
                    return false;
                }
                if !text.is_empty() {
                    let bytes = text.as_bytes();
                    let mut i = 0;
                    while i < bytes.len() {
                        if !is_numeric_field_byte(bytes[i]) {
                            return false;
                        }
                        i += 1;
                    }
                    true
                } else if !mods.alt
                    && let K::Char(c) = key
                {
                    is_numeric_field_char(c)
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

/// Maximum simultaneous held keys tracked per [`KeyGate`].
/// Exceeds USB HID 6KRO and 10-finger physical limits while keeping the heap table tiny.
/// Under Kani, bounded to 4 (sufficient for the 3-slot symbolic proofs) so CBMC avoids
/// 32-slot symbolic array shift blowup; FIFO eviction at capacity is covered by unit tests.
#[cfg(not(kani))]
const MAX_HELD_KEYS: usize = 32;
#[cfg(kani)]
const MAX_HELD_KEYS: usize = 4;

/// Identifier for a held key in [`KeyGate`]: prefers the OS physical keycode
/// when the backend supplies one, falling back to a case-folded [`NativeKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldKeyId {
    Physical(u32),
    Logical(NativeKey),
}

/// Press-time owner of a tracked held key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldOwner {
    Admitted,
    Passed,
}

/// Single held-key record unifying press-time ownership and logical key identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldEntry {
    id: HeldKeyId,
    /// Press-time logical key (`None` only for composing dead-key/IME presses).
    key: Option<NativeKey>,
    owner: HeldOwner,
}

/// Fixed-capacity FIFO-ordered table of currently held keys, heap-allocated lazily
/// behind `Option<Box<HeldTable>>` so [`KeyGate`] stays 48 bytes inline (8 bytes for
/// the table pointer) while avoiding `Vec` reallocation branches in Kani/CBMC proofs.
#[derive(Clone)]
struct HeldTable {
    entries: [HeldEntry; MAX_HELD_KEYS],
    len: usize,
}

impl Default for HeldTable {
    fn default() -> Self {
        Self {
            entries: [HeldEntry {
                id: HeldKeyId::Logical(NativeKey::Unknown(0)),
                key: None,
                owner: HeldOwner::Admitted,
            }; MAX_HELD_KEYS],
            len: 0,
        }
    }
}

impl std::fmt::Debug for HeldTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl HeldTable {
    fn as_slice(&self) -> &[HeldEntry] {
        &self.entries[..self.len]
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn position(&self, id: HeldKeyId) -> Option<usize> {
        let mut i = 0;
        while i < self.len {
            if self.entries[i].id == id {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    fn find(&self, id: HeldKeyId) -> Option<HeldEntry> {
        self.position(id).map(|i| self.entries[i])
    }

    fn remove_at(&mut self, pos: usize) -> HeldEntry {
        let entry = self.entries[pos];
        self.len -= 1;
        // Concrete loop index avoids symbolic-index array updates in Kani/CBMC
        // while remaining a tiny fixed shift at runtime.
        let mut i = 0;
        while i < MAX_HELD_KEYS - 1 {
            if i >= pos && i < self.len {
                self.entries[i] = self.entries[i + 1];
            }
            i += 1;
        }
        entry
    }

    fn upsert(&mut self, entry: HeldEntry) {
        if let Some(pos) = self.position(entry.id) {
            let _ = self.remove_at(pos);
        } else if self.len == MAX_HELD_KEYS {
            // FIFO eviction: drop the oldest stale entry so the newest live key stays tracked.
            let _ = self.remove_at(0);
        }
        self.entries[self.len] = entry;
        self.len += 1;
    }
}

/// Storage wrapper for [`HeldTable`]: lazily heap-allocated (`Option<Box<HeldTable>>`,
/// 8 bytes inline) at runtime so [`KeyGate`] stays 48 bytes on the stack, and stored
/// inline under `#[cfg(kani)]` (where `MAX_HELD_KEYS == 4`, 104 bytes) to avoid symbolic
/// heap-object aliasing inside CBMC loops.
#[cfg(not(kani))]
#[derive(Debug, Default)]
struct HeldSlot(Option<Box<HeldTable>>);

#[cfg(not(kani))]
impl HeldSlot {
    fn as_deref(&self) -> Option<&HeldTable> {
        self.0.as_deref()
    }

    fn as_deref_mut(&mut self) -> Option<&mut HeldTable> {
        self.0.as_deref_mut()
    }

    fn get_or_init(&mut self) -> &mut HeldTable {
        self.0.get_or_insert_with(|| Box::new(HeldTable::default()))
    }
}

#[cfg(kani)]
#[derive(Debug, Default)]
struct HeldSlot(HeldTable);

#[cfg(kani)]
impl HeldSlot {
    fn as_deref(&self) -> Option<&HeldTable> {
        Some(&self.0)
    }

    fn as_deref_mut(&mut self) -> Option<&mut HeldTable> {
        Some(&mut self.0)
    }

    fn get_or_init(&mut self) -> &mut HeldTable {
        &mut self.0
    }
}

/// Win32 virtual-key code (`VK_PROCESSKEY`) delivered on `WM_KEYDOWN` when an
/// active IME intercepts a keystroke before translation.
#[cfg(any(target_os = "windows", test))]
pub(crate) const WIN32_VK_PROCESSKEY: u32 = 0xE5;

/// Whether a Win32 virtual-key code is `VK_PROCESSKEY` (`0xE5`), indicating
/// an IME-intercepted keystroke that must never be forwarded to a host DAW.
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(crate) const fn is_ime_process_key(vk: u32) -> bool {
    vk == WIN32_VK_PROCESSKEY
}

/// Applies [`KeyClaims`] in a backend's key callback. A held key keeps the
/// press-time owner (editor or host) and press-time logical key across
/// auto-repeats and mid-hold claim or modifier changes so its release always
/// matches its press.
#[derive(Debug, Default)]
pub(crate) struct KeyGate {
    claims: KeyClaims,
    /// Fixed-capacity FIFO-ordered held-key table (cap [`MAX_HELD_KEYS`], lazily boxed at runtime).
    /// Each `id` appears at most once, so admitted and passed keys are disjoint by construction.
    /// When `!self.hosted`, stores only physical-code identity entries (`HeldOwner::Admitted`).
    held: HeldSlot,
    /// A host window sits behind this one. Until the editor publishes its
    /// claims, and in a window with no host, every key is kept.
    hosted: bool,
}

impl KeyGate {
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    pub(crate) fn reset_for(&mut self, reason: crate::native_window::ResetReason) -> bool {
        if !reason.resets_keyboard() {
            return false;
        }
        self.clear_held();
        true
    }

    /// Creates a gate already configured for an embedded window sitting over a host.
    #[must_use]
    pub(crate) fn new_hosted() -> Self {
        Self {
            hosted: true,
            ..Self::default()
        }
    }

    /// Clears all tracked held-key ownership, composing codes, and press-time
    /// logical key identity (e.g. on window focus loss or leaving hosted mode).
    pub(crate) fn clear_held(&mut self) {
        if let Some(table) = self.held.as_deref_mut() {
            table.clear();
        }
    }

    /// Updates whether a host window sits behind this one.
    ///
    /// Leaving hosted mode (`true -> false`) clears tracked entries so stale
    /// hosted ownership cannot survive a `hosted: true -> false -> true` cycle,
    /// while repeated standalone updates (`false -> false`) keep mid-hold
    /// press-time key identities intact.
    pub(crate) fn set_hosted(&mut self, hosted: bool) {
        if self.hosted && !hosted {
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

    /// Whether the editor currently accepts composed text/IME input (standalone,
    /// or a focused text field in hosted mode).
    ///
    /// Returns `false` for [`FieldClaim::Numeric`] in hosted mode so dead-key
    /// composition cannot swallow digits or leak composed superscripts to the DAW.
    #[cfg(any(target_os = "linux", test))]
    #[must_use]
    pub(crate) fn accepts_text(&self) -> bool {
        !self.hosted || self.claims.field == FieldClaim::Text
    }

    /// Marks `physical_code` as editor-owned for a dead-key or IME compose press,
    /// returning `true` if the editor owns the key or `false` if an existing
    /// host-held press retains ownership across an auto-repeat (`is_repeat == true`).
    #[must_use]
    pub(crate) fn admit_composing(&mut self, physical_code: u32, is_repeat: bool) -> bool {
        let id = HeldKeyId::Physical(physical_code);
        if !self.hosted {
            if !is_repeat
                && let Some(table) = self.held.as_deref_mut()
                && let Some(pos) = table.position(id)
            {
                let _ = table.remove_at(pos);
            }
            return true;
        }
        if is_repeat && let Some(entry) = self.held.as_deref().and_then(|t| t.find(id)) {
            return entry.owner == HeldOwner::Admitted;
        }
        self.upsert_held(HeldEntry {
            id,
            key: None,
            owner: HeldOwner::Admitted,
        });
        true
    }

    /// Whether the editor currently claims any keyboard input (field focus, navigation, or shortcuts).
    #[cfg(any(target_os = "windows", test))]
    #[must_use]
    pub(crate) fn wants_any_key(&self) -> bool {
        self.claims.wants_any_key()
    }

    /// Whether a text or numeric field currently holds focus (used by Win32 `WM_CUT`/`WM_COPY`/`WM_PASTE`).
    #[cfg(any(target_os = "windows", test))]
    #[must_use]
    pub(crate) fn wants_text(&self) -> bool {
        self.claims.field != FieldClaim::None
    }

    fn upsert_held(&mut self, entry: HeldEntry) {
        self.held.get_or_init().upsert(entry);
    }

    #[cfg(any(test, kani))]
    fn held_slice(&self) -> &[HeldEntry] {
        self.held.as_deref().map_or(&[], HeldTable::as_slice)
    }

    #[cfg(test)]
    fn held_count(&self, owner: HeldOwner) -> usize {
        self.held_slice()
            .iter()
            .filter(|e| e.owner == owner)
            .count()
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
    /// Treats `pressed == true` as a fresh press (`is_repeat = false`).
    #[cfg(test)]
    pub(crate) fn admit(
        &mut self,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
    ) -> bool {
        self.admit_and_resolve_key(None, key, text, mods, pressed, false)
            .0
    }

    /// Evaluates press/repeat/release ownership and resolves the press-time logical
    /// [`NativeKey`] atomically.
    ///
    /// - On a fresh press (`pressed && !is_repeat`), evaluates [`KeyClaims`] (when
    ///   hosted) and records both ownership and press-time logical key (including
    ///   when `physical_code == None`, e.g. Win32 synthetic injected keys), overwriting
    ///   any stale entry left by a missed `KeyUp`.
    /// - On auto-repeat (`pressed && is_repeat`), preserves both the press-time owner
    ///   and the press-time logical key even if focus, modifiers, or [`KeyClaims`] changed.
    /// - On release (`!pressed`), routes to the press-time owner (or current [`KeyClaims`]
    ///   if untracked), resolves the press-time logical key (falling back to `key`), and
    ///   removes the entry in FIFO-preserving order.
    pub(crate) fn admit_and_resolve_key(
        &mut self,
        physical_code: Option<u32>,
        key: NativeKey,
        text: &str,
        mods: NativeMods,
        pressed: bool,
        is_repeat: bool,
    ) -> (bool, NativeKey) {
        let id = match physical_code {
            Some(code) => HeldKeyId::Physical(code),
            None => HeldKeyId::Logical(Self::key_id(key)),
        };
        if !pressed {
            if let Some(table) = self.held.as_deref_mut()
                && let Some(pos) = table.position(id)
            {
                let entry = table.remove_at(pos);
                let kept = !self.hosted || entry.owner == HeldOwner::Admitted;
                return (kept, entry.key.unwrap_or(key));
            }
            let kept = !self.hosted || self.claims.claims(key, text, mods);
            return (kept, key);
        }
        if is_repeat && let Some(entry) = self.held.as_deref().and_then(|t| t.find(id)) {
            let kept = !self.hosted || entry.owner == HeldOwner::Admitted;
            return (kept, entry.key.unwrap_or(key));
        }
        if !self.hosted {
            if physical_code.is_some() {
                self.upsert_held(HeldEntry {
                    id,
                    key: Some(key),
                    owner: HeldOwner::Admitted,
                });
            }
            return (true, key);
        }
        let keep = self.claims.claims(key, text, mods);
        self.upsert_held(HeldEntry {
            id,
            key: Some(key),
            owner: if keep {
                HeldOwner::Admitted
            } else {
                HeldOwner::Passed
            },
        });
        (keep, key)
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

    fn field_claims(field: FieldClaim) -> KeyClaims {
        KeyClaims {
            field,
            ..KeyClaims::default()
        }
    }

    fn hosted_with(field: FieldClaim) -> KeyGate {
        let mut gate = KeyGate::new_hosted();
        gate.set(&field_claims(field), true);
        gate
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
        let command = NativeMods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..none
        };
        for c in [&text, &numeric] {
            assert!(
                c.claims(NativeKey::Backspace, "", none)
                    && c.claims(NativeKey::Char('v'), "", command),
                "editing and paste"
            );
            assert!(
                !c.claims(NativeKey::Char('s'), "", command),
                "Cmd/Ctrl+S saves in the host"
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
    fn numeric_field_claims_audio_unit_suffixes_without_leaking_host_hotkeys() {
        let none = NativeMods::default();
        let shift = NativeMods {
            shift: true,
            ..none
        };
        let ctrl = NativeMods { ctrl: true, ..none };
        let numeric = KeyClaims {
            field: FieldClaim::Numeric,
            ..KeyClaims::default()
        };

        // Audio unit suffixes & infinity tokens (e.g. 2.5k, -inf, 12dB, 50ms, 440Hz, 100%, inf)
        // must be claimed so typing them into a numeric field never leaks single-letter DAW hotkeys.
        for (ch, m) in [
            ('k', none),
            ('K', shift),
            ('m', none),
            ('M', shift),
            ('s', none),
            ('S', shift),
            ('d', none),
            ('D', shift),
            ('b', none),
            ('B', shift),
            ('i', none),
            ('I', shift),
            ('n', none),
            ('N', shift),
            ('f', none),
            ('F', shift),
            ('h', none),
            ('H', shift),
            ('z', none),
            ('Z', shift),
            ('%', shift),
        ] {
            let s = ch.to_string();
            assert!(
                numeric.claims(NativeKey::Char(ch), &s, m),
                "FieldClaim::Numeric must claim audio unit char {ch:?}"
            );
            assert!(
                numeric.claims(NativeKey::Char(ch), "", m),
                "FieldClaim::Numeric must claim audio unit key {ch:?} even with empty text"
            );
        }
        assert!(numeric.claims(NativeKey::Unknown(0), "2.5kHz", none));
        assert!(numeric.claims(NativeKey::Unknown(0), "-inf", none));
        assert!(numeric.claims(NativeKey::Unknown(0), "12dB", none));
        assert!(numeric.claims(NativeKey::Unknown(0), "50ms", none));
        assert!(numeric.claims(NativeKey::Unknown(0), "440Hz", none));
        assert!(numeric.claims(NativeKey::Unknown(0), "100%", none));

        // Non-unit DAW hotkeys, Ctrl chords, and Alt menu mnemonics (Win32 empty text & X11 char
        // text) must still pass to the host.
        let alt = NativeMods { alt: true, ..none };
        let ctrl_alt = NativeMods {
            ctrl: true,
            alt: true,
            ..none
        };
        for (k, t, m) in [
            (NativeKey::Space, " ", none),
            (NativeKey::Char('a'), "a", none),
            (NativeKey::Char('r'), "r", none),
            (NativeKey::Char('q'), "q", none),
            (NativeKey::Char('l'), "l", none),
            (NativeKey::Char('p'), "p", none),
            (NativeKey::Char('s'), "s", ctrl),
            (NativeKey::Char('k'), "k", ctrl),
            (NativeKey::Char('f'), "", alt),
            (NativeKey::Char('f'), "f", alt),
            (NativeKey::Char('s'), "", alt),
            (NativeKey::Char('s'), "s", alt),
            (NativeKey::Char('m'), "", alt),
            (NativeKey::Char('m'), "m", alt),
            (NativeKey::Char('h'), "h", alt),
            (NativeKey::Char('f'), "", ctrl_alt),
        ] {
            assert!(
                !numeric.claims(k, t, m),
                "FieldClaim::Numeric must pass non-unit/mnemonic/chord key ({k:?}, {t:?}, {m:?}) to host"
            );
        }
        // Legacy host-forwarded AltGr (Ctrl+Alt) with actual numeric text is still admitted.
        assert!(numeric.claims(NativeKey::Char('5'), "%", ctrl_alt));
    }

    #[test]
    fn field_claims_command_shortcut_respects_os_modifier() {
        let ctrl = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };
        let meta = NativeMods {
            meta: true,
            ..NativeMods::default()
        };
        let altgr = NativeMods {
            ctrl: true,
            alt: true,
            ..NativeMods::default()
        };
        let text = field_claims(FieldClaim::Text);

        // macOS: Cmd+C is claimed, Ctrl+C is not.
        assert!(text.field_claims_for_os(NativeKey::Char('c'), "", meta, true));
        assert!(!text.field_claims_for_os(NativeKey::Char('c'), "", ctrl, true));
        // Windows/Linux: Ctrl+C is claimed, Meta/Super+C is not.
        assert!(text.field_claims_for_os(NativeKey::Char('c'), "", ctrl, false));
        assert!(!text.field_claims_for_os(NativeKey::Char('c'), "", meta, false));
        // AltGr+C without text is never a clipboard shortcut on either OS, while AltGr printable text stays text.
        assert!(!altgr.command_for_os(true));
        assert!(!altgr.command_for_os(false));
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
    fn key_gate_admits_cua_clipboard_chords_only_when_field_focused() {
        let none = NativeMods::default();
        let shift = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        let ctrl = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };

        let mut gate = KeyGate::new_hosted();
        gate.set(&KeyClaims::default(), true);
        assert!(!gate.wants_text());
        assert!(!gate.admit(NativeKey::Insert, "", shift, true));
        assert!(!gate.admit(NativeKey::Insert, "", ctrl, true));
        assert!(!gate.admit(NativeKey::Delete, "", shift, true));

        for field in [FieldClaim::Text, FieldClaim::Numeric] {
            gate.clear_held();
            gate.set(
                &KeyClaims {
                    field,
                    ..KeyClaims::default()
                },
                true,
            );
            assert!(gate.wants_text());
            assert!(
                gate.admit(NativeKey::Insert, "", shift, true),
                "Shift+Insert must be admitted for {field:?}"
            );
            assert!(gate.admit(NativeKey::Insert, "", shift, false));
            assert!(
                gate.admit(NativeKey::Insert, "", ctrl, true),
                "Ctrl+Insert must be admitted for {field:?}"
            );
            assert!(gate.admit(NativeKey::Insert, "", ctrl, false));
            assert!(
                gate.admit(NativeKey::Delete, "", shift, true),
                "Shift+Delete must be admitted for {field:?}"
            );
            assert!(gate.admit(NativeKey::Delete, "", shift, false));
            assert!(
                !gate.admit(NativeKey::Insert, "", none, true),
                "bare Insert must stay passed to host for {field:?}"
            );
        }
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
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Char('a'), "a", none, true, false)
                .0
        );
        // Focus enters a text field mid-hold.
        gate.set(&text, true);
        // Auto-repeat MUST stay with the host (even across Shift case change).
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Char('a'), "a", none, true, true)
                .0,
            "auto-repeat must not steal a held host key"
        );
        assert!(
            !gate
                .admit_and_resolve_key(
                    None,
                    NativeKey::Char('A'),
                    "A",
                    mods(false, true),
                    true,
                    true
                )
                .0,
            "shifted auto-repeat must stay with the host"
        );
        assert_eq!(
            gate.held_count(HeldOwner::Passed),
            1,
            "auto-repeat must not duplicate held keys"
        );
        assert_eq!(gate.held_count(HeldOwner::Admitted), 0);
        // Release MUST still go to the host so no DAW key/note gets stuck.
        assert_eq!(
            gate.admit_and_resolve_key(None, NativeKey::Char('A'), "", none, false, false),
            (false, NativeKey::Char('a')),
            "release must match press owner (host) and press-time logical key"
        );
        assert!(gate.held_slice().is_empty());
        // Fresh press now goes to the editor, and stays with editor across focus loss.
        assert!(
            gate.admit_and_resolve_key(None, NativeKey::Char('a'), "a", none, true, false)
                .0
        );
        gate.set(&KeyClaims::default(), true);
        assert!(
            gate.admit_and_resolve_key(None, NativeKey::Char('a'), "a", none, true, true)
                .0,
            "auto-repeat must not split an editor-owned key to the host"
        );
        assert_eq!(gate.held_count(HeldOwner::Admitted), 1);
        assert_eq!(gate.held_count(HeldOwner::Passed), 0);
        assert_eq!(
            gate.admit_and_resolve_key(None, NativeKey::Char('A'), "", none, false, false),
            (true, NativeKey::Char('a')),
            "release must match press owner (editor) and press-time logical key"
        );
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn fresh_press_recovers_after_missed_keyup_and_clear_held_resets_state() {
        let none = NativeMods::default();
        let meta = NativeMods {
            meta: true,
            ..NativeMods::default()
        };
        let text = field_claims(FieldClaim::Text);
        let mut gate = KeyGate::new_hosted();

        // Simulate macOS Cmd+S where performKeyEquivalent suppresses KeyUp('s').
        assert!(!gate.admit(NativeKey::Char('s'), "s", meta, true));
        assert_eq!(gate.held_count(HeldOwner::Passed), 1);

        // User focuses a text field and types a fresh 's': MUST be admitted, not dropped!
        gate.set(&text, true);
        assert!(
            gate.admit(NativeKey::Char('s'), "s", none, true),
            "fresh press must overwrite stale passed entry from missed KeyUp"
        );
        assert_eq!(gate.held_count(HeldOwner::Passed), 0);
        assert_eq!(gate.held_count(HeldOwner::Admitted), 1);

        // Simulate platform Command+C (Cmd+C on macOS, Ctrl+C on Windows/Linux) where KeyUp('c')
        // is suppressed while in a text field.
        let cmd = NativeMods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..NativeMods::default()
        };
        assert!(gate.admit(NativeKey::Char('c'), "c", cmd, true));
        // User blurs the text field and presses fresh 'c' for a DAW shortcut.
        gate.set(&KeyClaims::default(), true);
        assert!(
            !gate.admit(NativeKey::Char('c'), "c", none, true),
            "fresh press must overwrite stale admitted entry after blur"
        );
        assert_eq!(gate.held_count(HeldOwner::Passed), 1);

        // Focus loss clears all tracked held keys.
        gate.clear_held();
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn hosted_transition_clears_stale_passed_keys() {
        let none = NativeMods::default();
        let text = field_claims(FieldClaim::Text);
        let mut gate = KeyGate::new_hosted();

        // Press goes to the host.
        assert!(!gate.admit(NativeKey::Char('z'), "z", none, true));
        // Transition to unhosted (no host behind window): passed state clears.
        gate.set(&KeyClaims::default(), false);
        assert!(
            gate.held_slice().is_empty(),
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
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn new_hosted_and_set_hosted_manage_ownership_lifecycle() {
        let none = NativeMods::default();
        let text = field_claims(FieldClaim::Text);
        let mut gate = KeyGate::new_hosted();
        // Hosted from creation: unclaimed key immediately goes to the host.
        assert!(!gate.admit(NativeKey::Char('k'), "k", none, true));
        gate.set(&text, true);
        assert!(gate.admit(NativeKey::Char('x'), "x", none, true));
        assert_eq!(gate.held_count(HeldOwner::Passed), 1);
        assert_eq!(gate.held_count(HeldOwner::Admitted), 1);

        // Detaching from host clears all held entries.
        gate.set_hosted(false);
        assert!(gate.held_slice().is_empty());
        assert!(gate.admit(NativeKey::Char('k'), "k", none, true));
        assert!(gate.held_slice().is_empty());

        // Re-entering hosted mode (with text field still active) starts clean.
        gate.set_hosted(true);
        assert!(gate.admit(NativeKey::Char('k'), "", none, false));
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn unicode_single_scalar_case_folding_matches_press_and_release() {
        let none = NativeMods::default();
        let text = field_claims(FieldClaim::Text);
        let mut gate = KeyGate::new_hosted();

        for (upper, lower) in [('Ä', 'ä'), ('É', 'é')] {
            gate.set(&KeyClaims::default(), true);
            assert!(
                !gate
                    .admit_and_resolve_key(None, NativeKey::Char(lower), "", none, true, false)
                    .0
            );
            gate.set(&text, true);
            assert!(
                !gate
                    .admit_and_resolve_key(
                        None,
                        NativeKey::Char(upper),
                        "",
                        mods(false, true),
                        true,
                        true
                    )
                    .0,
                "auto-repeat of {upper} must match held {lower}"
            );
            assert!(
                !gate
                    .admit_and_resolve_key(None, NativeKey::Char(upper), "", none, false, false)
                    .0,
                "release of {upper} must match held {lower}"
            );
            assert!(gate.held_slice().is_empty());
        }
        // Multi-scalar lowercase ('İ' -> "i\u{0307}") falls back cleanly without panicking.
        gate.set(&KeyClaims::default(), true);
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Char('İ'), "İ", none, true, false)
                .0
        );
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Char('İ'), "", none, false, false)
                .0
        );
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn held_keys_fifo_evicts_oldest_on_overflow_even_after_middle_release() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = field_claims(FieldClaim::Text);
        let mut gate = KeyGate::new_hosted();

        // Fill table to capacity with physical keys 0..MAX_HELD_KEYS (all host-owned).
        for code in 0..MAX_HELD_KEYS as u32 {
            assert_eq!(
                gate.admit_and_resolve_key(
                    Some(code),
                    NativeKey::Char('!'),
                    "!",
                    shift,
                    true,
                    false
                ),
                (false, NativeKey::Char('!'))
            );
        }
        // Release a middle key (code 1), then push 4 more keys (MAX..MAX+4).
        // True FIFO (non-swap remove) must evict 0, 2, 3 (oldest live), keeping 4..MAX+4.
        assert_eq!(
            gate.admit_and_resolve_key(Some(1), NativeKey::Char('x'), "", none, false, false),
            (false, NativeKey::Char('!'))
        );
        for code in (MAX_HELD_KEYS as u32)..(MAX_HELD_KEYS as u32 + 4) {
            assert_eq!(
                gate.admit_and_resolve_key(
                    Some(code),
                    NativeKey::Char('!'),
                    "!",
                    shift,
                    true,
                    false
                ),
                (false, NativeKey::Char('!'))
            );
        }
        assert_eq!(gate.held_slice().len(), MAX_HELD_KEYS);
        gate.set(&text, true);
        for evicted in [0u32, 2, 3] {
            assert_eq!(
                gate.admit_and_resolve_key(
                    Some(evicted),
                    NativeKey::Char('x'),
                    "",
                    none,
                    false,
                    false
                ),
                (true, NativeKey::Char('x')),
                "oldest live code {evicted} must be evicted on FIFO overflow"
            );
        }
        for live in 4..(MAX_HELD_KEYS as u32 + 4) {
            assert_eq!(
                gate.admit_and_resolve_key(Some(live), NativeKey::Char('x'), "", none, true, true),
                (false, NativeKey::Char('!')),
                "live key {live} must remain host-owned with press identity across repeat"
            );
            assert_eq!(
                gate.admit_and_resolve_key(
                    Some(live),
                    NativeKey::Char('x'),
                    "",
                    none,
                    false,
                    false
                ),
                (false, NativeKey::Char('!')),
                "live key {live} must release to host with press identity"
            );
        }
        assert!(gate.held_slice().is_empty());

        // Also verify upsert preserves true FIFO order (not swap_remove) on fresh re-press:
        // fill [0..MAX], fresh re-press 1 -> [0, 2..MAX-1, 1], then push MAX and MAX+1 ->
        // evicts 0 and 2, while MAX-1 (newest pre-repress key) MUST remain live.
        gate.set(&KeyClaims::default(), true);
        for code in 0..MAX_HELD_KEYS as u32 {
            assert!(
                !gate
                    .admit_and_resolve_key(
                        Some(code),
                        NativeKey::Char('!'),
                        "!",
                        shift,
                        true,
                        false
                    )
                    .0
            );
        }
        assert!(
            !gate
                .admit_and_resolve_key(Some(1), NativeKey::Char('@'), "@", shift, true, false)
                .0
        );
        for code in (MAX_HELD_KEYS as u32)..(MAX_HELD_KEYS as u32 + 2) {
            assert!(
                !gate
                    .admit_and_resolve_key(
                        Some(code),
                        NativeKey::Char('!'),
                        "!",
                        shift,
                        true,
                        false
                    )
                    .0
            );
        }
        gate.set(&text, true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(2), NativeKey::Char('x'), "", none, false, false),
            (true, NativeKey::Char('x')),
            "upsert re-press must keep key 2 ahead of newest key in FIFO order"
        );
        let newest_pre_repress = MAX_HELD_KEYS as u32 - 1;
        assert_eq!(
            gate.admit_and_resolve_key(
                Some(newest_pre_repress),
                NativeKey::Char('x'),
                "",
                none,
                false,
                false
            ),
            (false, NativeKey::Char('!')),
            "upsert re-press must not swap newest key into evicted front slot"
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(1), NativeKey::Char('x'), "", none, false, false),
            (false, NativeKey::Char('@')),
            "re-pressed key 1 must remain live with its updated press identity"
        );
    }

    #[test]
    fn physical_keycode_matches_shift_released_before_key_and_non_latin_release() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = field_claims(FieldClaim::Text);
        let mut gate = hosted_with(FieldClaim::Text);

        // Case 1: Shift+1 ('!') admitted in text field, then Shift released + field blurred.
        assert!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false)
                .0
        );
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, false, false),
            (true, NativeKey::Char('!')),
            "release of shifted key after Shift-up must match physical keycode"
        );
        assert!(gate.held_slice().is_empty());

        // Case 2: Shift+1 passed to host when idle, text field gains focus mid-hold.
        assert!(
            !gate
                .admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false)
                .0
        );
        gate.set(&text, true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, true, true),
            (false, NativeKey::Char('!'))
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, false, false),
            (false, NativeKey::Char('!'))
        );
        assert!(gate.held_slice().is_empty());

        // Case 3: Cyrillic press resolved to Char('а'), release falls back to Unknown(0x06C1).
        assert!(
            gate.admit_and_resolve_key(Some(38), NativeKey::Char('а'), "а", none, true, false)
                .0
        );
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(
                Some(38),
                NativeKey::Unknown(0x06C1),
                "",
                none,
                false,
                false
            ),
            (true, NativeKey::Char('а'))
        );
        assert!(gate.held_slice().is_empty());

        // Case 4: Synthetic Win32 key (scancode == 0 -> physical_code == None) with Shift-up mid-hold.
        gate.set(&text, true);
        assert_eq!(
            gate.admit_and_resolve_key(None, NativeKey::Char('A'), "A", shift, true, false),
            (true, NativeKey::Char('A'))
        );
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(None, NativeKey::Char('a'), "", none, false, false),
            (true, NativeKey::Char('A')),
            "logical-only Shift-up release must preserve press-time logical NativeKey"
        );
        assert!(gate.held_slice().is_empty());

        // Win32 physical code helper: scancode 0 -> None, regular & extended scancodes -> Some(code).
        assert_eq!(win32_physical_code(0), None);
        assert_eq!(win32_physical_code(1isize << 24), None);
        assert_eq!(win32_physical_code(0x1Eisize << 16), Some(0x1E));
        assert_eq!(
            win32_physical_code((0x1Cisize << 16) | (1isize << 24)),
            Some(0x11C)
        );
    }

    #[test]
    fn accepts_text_is_true_only_for_text_field_when_hosted() {
        let mut gate = KeyGate::new_hosted();
        assert!(
            !gate.accepts_text(),
            "FieldClaim::None must not accept text"
        );

        gate.set(&field_claims(FieldClaim::Text), true);
        assert!(gate.accepts_text(), "FieldClaim::Text must accept text");

        gate.set(&field_claims(FieldClaim::Numeric), true);
        assert!(
            !gate.accepts_text(),
            "FieldClaim::Numeric must disable dead-key compose in hosted mode"
        );

        gate.set(
            &KeyClaims {
                navigation: true,
                shortcuts: vec![(NativeKey::Space, NativeMods::default())],
                ..KeyClaims::default()
            },
            true,
        );
        assert!(!gate.accepts_text(), "nav/shortcuts without text field");

        gate.set(&KeyClaims::default(), false);
        assert!(gate.accepts_text(), "standalone always accepts text");
    }

    #[test]
    fn mid_hold_shift_release_preserves_ownership_and_resolves_press_identity() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = field_claims(FieldClaim::Text);

        // 1. Hosted editor-owned: Shift+1 ('!') pressed, blur + Shift-up -> repeat and release
        // both stay editor-owned AND resolve press-time Char('!').
        let mut gate = hosted_with(FieldClaim::Text);
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false),
            (true, NativeKey::Char('!'))
        );
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "1", none, true, true),
            (true, NativeKey::Char('!')),
            "repeat after Shift-up must resolve press-time Char('!') to avoid stuck held_keys"
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, false, false),
            (true, NativeKey::Char('!'))
        );
        assert!(gate.held_slice().is_empty());

        // 2. Hosted host-owned: Shift+1 passed to DAW, focus text + Shift-up -> repeat and
        // release both stay host-owned AND resolve press-time Char('!').
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false),
            (false, NativeKey::Char('!'))
        );
        gate.set(&text, true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "1", none, true, true),
            (false, NativeKey::Char('!'))
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, false, false),
            (false, NativeKey::Char('!'))
        );
        assert!(gate.held_slice().is_empty());

        // 3. Standalone (unhosted): mid-hold gate.set(&claims, false) must NOT wipe press identity!
        let mut standalone = KeyGate::default();
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(10),
                NativeKey::Char('!'),
                "!",
                shift,
                true,
                false
            ),
            (true, NativeKey::Char('!'))
        );
        standalone.set(&text, false);
        assert_eq!(
            standalone.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "1", none, true, true),
            (true, NativeKey::Char('!')),
            "standalone set(..., false) mid-hold must preserve press-time identity"
        );
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(10),
                NativeKey::Char('1'),
                "",
                none,
                false,
                false
            ),
            (true, NativeKey::Char('!'))
        );
        assert!(standalone.held_slice().is_empty());

        // 4. Fresh re-press after missed KeyUp overwrites prior press-time identity.
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false),
            (true, NativeKey::Char('!'))
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "1", none, true, false),
            (true, NativeKey::Char('1'))
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('x'), "", none, false, false),
            (true, NativeKey::Char('1')),
            "fresh re-press must overwrite stale press-time identity"
        );
        assert!(gate.held_slice().is_empty());
    }

    #[test]
    fn dead_key_and_ime_composing_press_never_leaks_release_to_host() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = field_claims(FieldClaim::Text);
        let mut gate = hosted_with(FieldClaim::Text);

        // 1. macOS dead-key (`interpretKeyEvents:` consumes press on keyCode 0x1E).
        assert!(gate.admit_composing(0x1E, false));
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(
                Some(0x1E),
                NativeKey::Unknown(0x1E),
                "",
                none,
                false,
                false
            ),
            (true, NativeKey::Unknown(0x1E)),
            "macOS dead-key release must remain editor-owned"
        );
        assert!(gate.held_slice().is_empty());

        // 2. X11 XFilterEvent dead-key press on keycode 48 stays editor-owned across repeat & release.
        gate.set(&text, true);
        assert!(gate.admit_composing(48, false));
        gate.set(&KeyClaims::default(), true);
        assert!(gate.admit_composing(48, true));
        assert!(
            gate.admit_and_resolve_key(
                Some(48),
                NativeKey::Unknown(0xFE51),
                "",
                none,
                false,
                false
            )
            .0
        );
        assert!(gate.held_slice().is_empty());

        // 3. Win32 VK_PROCESSKEY (0xE5): predicate + stale identity cleared before IME takeover.
        assert!(is_ime_process_key(WIN32_VK_PROCESSKEY) && is_ime_process_key(0xE5));
        assert!(
            !is_ime_process_key(0x41) && !is_ime_process_key(0x20) && !is_ime_process_key(0x0D)
        );
        gate.set(&text, true);
        assert!(
            gate.admit_and_resolve_key(Some(0x1E), NativeKey::Char('!'), "!", shift, true, false)
                .0
        );
        assert!(gate.admit_composing(0x1E, false));
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(0x1E), NativeKey::Char('a'), "", none, false, false),
            (true, NativeKey::Char('a')),
            "Win32 VK_PROCESSKEY release must stay editor-owned without inheriting stale identity"
        );
        assert!(gate.held_slice().is_empty());

        // 4. Fresh composing press promotes a stale host-owned Passed entry to Admitted.
        assert!(
            !gate
                .admit_and_resolve_key(Some(0x20), NativeKey::Char('a'), "a", none, true, false)
                .0
        );
        gate.set(&text, true);
        assert!(gate.admit_composing(0x20, false));
        gate.set(&KeyClaims::default(), true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(0x20), NativeKey::Char('a'), "", none, false, false),
            (true, NativeKey::Char('a')),
            "fresh composing press must move key from Passed to Admitted"
        );
        assert!(gate.held_slice().is_empty());

        // 5. Composing auto-repeat must NOT steal a host-held key.
        assert!(
            !gate
                .admit_and_resolve_key(Some(0x21), NativeKey::Char('b'), "b", none, true, false)
                .0
        );
        gate.set(&text, true);
        assert!(
            !gate.admit_composing(0x21, true),
            "composing auto-repeat must not steal a host-held Passed key"
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(0x21), NativeKey::Char('b'), "", none, false, false),
            (false, NativeKey::Char('b')),
            "release of host-held key after composing repeat must still go to host"
        );
        assert!(gate.held_slice().is_empty());

        // 6. Standalone composing branch: fresh composing clears stale identity, while
        // composing repeat preserves an existing held key's press-time identity.
        let mut standalone = KeyGate::default();
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(0x22),
                NativeKey::Char('!'),
                "!",
                shift,
                true,
                false
            ),
            (true, NativeKey::Char('!'))
        );
        assert!(standalone.admit_composing(0x22, true));
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(0x22),
                NativeKey::Char('a'),
                "",
                none,
                false,
                false
            ),
            (true, NativeKey::Char('!')),
            "standalone composing repeat must preserve existing press-time identity"
        );
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(0x22),
                NativeKey::Char('!'),
                "!",
                shift,
                true,
                false
            ),
            (true, NativeKey::Char('!'))
        );
        assert!(standalone.admit_composing(0x22, false));
        assert_eq!(
            standalone.admit_and_resolve_key(
                Some(0x22),
                NativeKey::Char('a'),
                "",
                none,
                false,
                false
            ),
            (true, NativeKey::Char('a')),
            "standalone fresh composing press must clear stale press-time identity"
        );
        assert!(standalone.held_slice().is_empty());
    }

    #[test]
    fn clear_held_atomically_resets_held_composing_and_press_identity() {
        let none = NativeMods::default();
        let shift = mods(false, true);
        let text = field_claims(FieldClaim::Text);
        let mut gate = hosted_with(FieldClaim::Text);

        assert!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('!'), "!", shift, true, false)
                .0
        );
        assert!(gate.admit_composing(48, false));
        gate.set(&KeyClaims::default(), true);
        assert!(
            !gate
                .admit_and_resolve_key(Some(11), NativeKey::Char('@'), "@", shift, true, false)
                .0
        );
        assert_eq!(gate.held_count(HeldOwner::Admitted), 2);
        assert_eq!(gate.held_count(HeldOwner::Passed), 1);

        gate.clear_held();
        assert!(gate.held_slice().is_empty());

        // Releases after clear_held follow current KeyClaims and release fallbacks.
        assert_eq!(
            gate.admit_and_resolve_key(Some(10), NativeKey::Char('1'), "", none, false, false),
            (false, NativeKey::Char('1'))
        );
        assert_eq!(
            gate.admit_and_resolve_key(Some(48), NativeKey::Unknown(48), "", none, false, false),
            (false, NativeKey::Unknown(48))
        );
        gate.set(&text, true);
        assert_eq!(
            gate.admit_and_resolve_key(Some(11), NativeKey::Char('2'), "", none, false, false),
            (true, NativeKey::Char('2'))
        );
    }

    #[test]
    fn physical_key_insert_and_numpad_scancodes_match_across_all_three_oses() {
        let win32_lparam = |scancode: u16, extended: bool| -> isize {
            ((scancode as isize) << 16) | (isize::from(extended) << 24)
        };
        let table: &[(PhysicalKey, u32, (u16, bool), u16)] = &[
            (PhysicalKey::Insert, 110, (0x52, true), 0x72),
            (PhysicalKey::Numpad0, 82, (0x52, false), 0x52),
            (PhysicalKey::Numpad1, 79, (0x4F, false), 0x53),
            (PhysicalKey::Numpad2, 80, (0x50, false), 0x54),
            (PhysicalKey::Numpad3, 81, (0x51, false), 0x55),
            (PhysicalKey::Numpad4, 75, (0x4B, false), 0x56),
            (PhysicalKey::Numpad5, 76, (0x4C, false), 0x57),
            (PhysicalKey::Numpad6, 77, (0x4D, false), 0x58),
            (PhysicalKey::Numpad7, 71, (0x47, false), 0x59),
            (PhysicalKey::Numpad8, 72, (0x48, false), 0x5B),
            (PhysicalKey::Numpad9, 73, (0x49, false), 0x5C),
            (PhysicalKey::NumpadDecimal, 83, (0x53, false), 0x41),
            (PhysicalKey::NumpadAdd, 78, (0x4E, false), 0x45),
            (PhysicalKey::NumpadSubtract, 74, (0x4A, false), 0x4E),
            (PhysicalKey::NumpadMultiply, 55, (0x37, false), 0x43),
            (PhysicalKey::NumpadDivide, 98, (0x35, true), 0x4B),
            (PhysicalKey::NumpadEnter, 96, (0x1C, true), 0x4C),
        ];
        for &(expected, evdev, (win_sc, win_ext), mac_kc) in table {
            assert_eq!(
                physical_key_from_evdev(evdev),
                Some(expected),
                "evdev {evdev} -> {expected:?}"
            );
            assert_eq!(
                physical_key_from_win32_lparam(win32_lparam(win_sc, win_ext)),
                Some(expected),
                "win32 scancode 0x{win_sc:02X} extended={win_ext} -> {expected:?}"
            );
            assert_eq!(
                physical_key_from_macos_keycode(mac_kc),
                Some(expected),
                "macos keycode 0x{mac_kc:02X} -> {expected:?}"
            );
        }
        // Verify extended-bit disambiguation on Win32 does not regress existing main/nav keys.
        assert_eq!(
            physical_key_from_win32_lparam(win32_lparam(0x1C, false)),
            Some(PhysicalKey::Enter)
        );
        assert_eq!(
            physical_key_from_win32_lparam(win32_lparam(0x35, false)),
            Some(PhysicalKey::Slash)
        );
        assert_eq!(
            physical_key_from_win32_lparam(win32_lparam(0x53, true)),
            Some(PhysicalKey::Delete)
        );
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

    fn count_slots(held: &[HeldEntry], owner: HeldOwner) -> [usize; 3] {
        let mut counts = [0usize; 3];
        let mut i = 0;
        while i < held.len() {
            let entry = held[i];
            if entry.owner == owner {
                if entry.id == HeldKeyId::Logical(NativeKey::Char('a')) {
                    counts[0] += 1;
                } else if entry.id == HeldKeyId::Logical(NativeKey::Char('7')) {
                    counts[1] += 1;
                } else if entry.id == HeldKeyId::Logical(NativeKey::Space) {
                    counts[2] += 1;
                } else {
                    assert!(false);
                }
            }
            i += 1;
        }
        counts
    }

    fn assert_gate_matches_oracle(gate: &KeyGate, owners: &[Owner; 3]) {
        let held = gate.held_slice();
        if !gate.hosted {
            assert!(held.is_empty());
        }
        let passed_counts = count_slots(held, HeldOwner::Passed);
        let admitted_counts = count_slots(held, HeldOwner::Admitted);
        for slot in 0..3 {
            assert!(passed_counts[slot] == usize::from(owners[slot] == Owner::Host));
            assert!(admitted_counts[slot] == usize::from(owners[slot] == Owner::Editor));
        }
        assert!(
            held.len()
                == passed_counts[0]
                    + passed_counts[1]
                    + passed_counts[2]
                    + admitted_counts[0]
                    + admitted_counts[1]
                    + admitted_counts[2]
        );
    }

    // Proof uses `#[cfg(kani)] const MAX_HELD_KEYS = 4` with inline fixed-capacity `HeldTable`
    // (`HeldSlot`) so CBMC verifies without heap aliasing or `Vec` realloc blowup.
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
                    assert!(gate.held_slice().is_empty());
                    owners = [Owner::None; 3];
                }
            } else if op == 1 {
                // Focus loss / explicit held-key reset.
                gate.clear_held();
                owners = [Owner::None; 3];
                assert!(gate.held_slice().is_empty());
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

                let kept = gate
                    .admit_and_resolve_key(None, key, text, mods, pressed, is_repeat)
                    .0;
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
            let kept = gate
                .admit_and_resolve_key(None, key, "", mods, false, false)
                .0;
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
        assert!(gate.held_slice().is_empty());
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
        let kept_down = gate
            .admit_and_resolve_key(None, key, "", mods, true, false)
            .0;
        assert!(kept_down == exact_match);

        // Clear shortcuts mid-hold: repeat and release MUST preserve press-time owner.
        gate.set(&KeyClaims::default(), true);
        let kept_repeat = gate
            .admit_and_resolve_key(None, key, "", mods, true, true)
            .0;
        assert!(kept_repeat == kept_down);
        let kept_up = gate
            .admit_and_resolve_key(None, key, "", mods, false, false)
            .0;
        assert!(kept_up == kept_down);
        assert!(gate.held_slice().is_empty());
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
        let is_clipboard_or_undo = (mods.command()
            && matches!(
                key,
                NativeKey::Char(
                    'a' | 'A' | 'c' | 'C' | 'v' | 'V' | 'x' | 'X' | 'y' | 'Y' | 'z' | 'Z'
                )
            ))
            || (matches!(key, NativeKey::Insert)
                && ((mods.shift && !mods.ctrl && !mods.alt && !mods.meta)
                    || (mods.ctrl && !mods.shift && !mods.alt && !mods.meta)));
        let is_numeric_char = is_numeric_field_char;
        let is_numeric_typed = !mods.meta
            && !(mods.ctrl && !mods.alt)
            && !(mods.alt && !mods.ctrl)
            && if has_text {
                is_numeric_char(text_char)
            } else {
                !mods.alt && matches!(key, NativeKey::Char(c) if is_numeric_char(c))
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
