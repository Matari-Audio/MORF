#![forbid(unsafe_code)]
//! Frame-independent interaction state for MORF: the input vocabulary, the
//! pointer gesture and the payload it carries, and element ancestry. `morf::Ui` owns the state and asks it; none of it knows
//! about the element tree, so each part is testable on its own.

use std::any::Any;
use std::collections::HashMap;

mod id;
pub use id::Id;

/// Shift scales a drag by this much.
pub const FINE_DRAG: f32 = 0.1;
/// Pointer travel, in logical px, that turns a press into a drag (and stops it being a click).
pub const DRAG_THRESHOLD: f32 = 4.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}
impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    #[inline]
    #[must_use]
    pub fn len(self) -> f32 {
        self.x.hypot(self.y)
    }
}
impl From<Vec2> for (f32, f32) {
    #[inline]
    fn from(v: Vec2) -> Self {
        (v.x, v.y)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Primary,
    Secondary,
    Middle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Buttons {
    pub primary: bool,
    pub secondary: bool,
    pub middle: bool,
}
impl Buttons {
    pub const NONE: Self = Self {
        primary: false,
        secondary: false,
        middle: false,
    };
    pub const PRIMARY: Self = Self {
        primary: true,
        secondary: false,
        middle: false,
    };
    pub const SECONDARY: Self = Self {
        primary: false,
        secondary: true,
        middle: false,
    };
    pub const MIDDLE: Self = Self {
        primary: false,
        secondary: false,
        middle: true,
    };
    pub const ALL: Self = Self {
        primary: true,
        secondary: true,
        middle: true,
    };
    #[inline]
    #[must_use]
    pub const fn from_button(b: Button) -> Self {
        Self::NONE.set(b, true)
    }
    #[inline]
    pub const fn contains(self, b: Button) -> bool {
        match b {
            Button::Primary => self.primary,
            Button::Secondary => self.secondary,
            Button::Middle => self.middle,
        }
    }
    #[inline]
    #[must_use]
    pub const fn set(mut self, b: Button, down: bool) -> Self {
        match b {
            Button::Primary => self.primary = down,
            Button::Secondary => self.secondary = down,
            Button::Middle => self.middle = down,
        }
        self
    }
    #[inline]
    #[must_use]
    pub const fn with(self, b: Button) -> Self {
        self.set(b, true)
    }
    #[inline]
    #[must_use]
    pub const fn without(self, b: Button) -> Self {
        self.set(b, false)
    }
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            primary: self.primary || other.primary,
            secondary: self.secondary || other.secondary,
            middle: self.middle || other.middle,
        }
    }
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> u8 {
        (self.primary as u8) | ((self.secondary as u8) << 1) | ((self.middle as u8) << 2)
    }
    #[inline]
    pub const fn is_empty(self) -> bool {
        !self.primary && !self.secondary && !self.middle
    }
}
impl From<Button> for Buttons {
    #[inline]
    fn from(b: Button) -> Self {
        Self::from_button(b)
    }
}
impl std::ops::BitOr for Buttons {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}
impl std::ops::BitOr<Button> for Buttons {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Button) -> Self {
        self.with(rhs)
    }
}
impl std::ops::BitOr<Buttons> for Button {
    type Output = Buttons;
    #[inline]
    fn bitor(self, rhs: Buttons) -> Buttons {
        rhs.with(self)
    }
}
impl std::ops::BitOr for Button {
    type Output = Buttons;
    #[inline]
    fn bitor(self, rhs: Self) -> Buttons {
        Buttons::from_button(self).with(rhs)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}
impl Mods {
    /// OS-appropriate command modifier (`Cmd` without `Alt` on macOS; `Ctrl` without `Alt` on
    /// Windows and Linux). `Ctrl+Alt` (`AltGr`) is never a command.
    #[inline]
    #[must_use]
    pub const fn command(self) -> bool {
        self.command_for_os(cfg!(target_os = "macos"))
    }

    /// Evaluates [`Self::command`] for an explicit OS target (`is_macos = true` selects macOS
    /// `Cmd`/`meta`, `false` selects Windows/Linux `Ctrl`), always excluding `Alt`/`AltGr`.
    #[inline]
    #[must_use]
    pub const fn command_for_os(self, is_macos: bool) -> bool {
        if is_macos {
            self.meta && !self.alt
        } else {
            self.ctrl && !self.alt
        }
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Space,
    Enter,
    Escape,
    Backspace,
    Delete,
    Insert,
    Tab,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    /// Function key (`1..=12` for `F1..=F12`).
    F(u8),
    Char(char),
}
impl Key {
    /// Keys a focused element acts on: what a host keeps from its parent window while an element holds the focus.
    #[inline]
    #[must_use]
    pub const fn is_focus_key(self) -> bool {
        !matches!(
            self,
            Self::Char(_)
                | Self::Backspace
                | Self::Delete
                | Self::Insert
                | Self::PageUp
                | Self::PageDown
                | Self::F(_)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress {
    pub key: Key,
    pub mods: Mods,
}

/// A keyboard press event carrying both logical [`Key`] and layout-independent [`PhysicalKey`],
/// active modifiers, and OS auto-repeat state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub code: Option<PhysicalKey>,
    pub mods: Mods,
    pub repeat: bool,
}

impl KeyEvent {
    /// Constructs a non-repeating key event without a physical scancode.
    #[inline]
    #[must_use]
    pub const fn new(key: Key, mods: Mods) -> Self {
        Self {
            key,
            code: None,
            mods,
            repeat: false,
        }
    }

    /// Attaches a layout-independent hardware [`PhysicalKey`].
    #[inline]
    #[must_use]
    pub const fn with_code(mut self, code: Option<PhysicalKey>) -> Self {
        self.code = code;
        self
    }

    /// Marks whether this event is an OS auto-repeat rather than an initial key press.
    #[inline]
    #[must_use]
    pub const fn with_repeat(mut self, repeat: bool) -> Self {
        self.repeat = repeat;
        self
    }

    /// Projects this event down to the lightweight `(key, mods)` [`KeyPress`].
    #[inline]
    #[must_use]
    pub const fn press(self) -> KeyPress {
        KeyPress {
            key: self.key,
            mods: self.mods,
        }
    }
}

impl From<KeyPress> for KeyEvent {
    #[inline]
    fn from(press: KeyPress) -> Self {
        Self::new(press.key, press.mods)
    }
}

impl From<KeyEvent> for KeyPress {
    #[inline]
    fn from(event: KeyEvent) -> Self {
        event.press()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ime {
    Preedit(String),
    Commit(String),
    Clear,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PointerInput {
    pub pos: Option<Vec2>,
    pub down: Buttons,
    pub pressed: Option<Button>,
    pub released: Option<Button>,
    pub mods: Mods,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Input {
    pub pointer: PointerInput,
    pub wheel: Vec2,
    pub keys: Vec<KeyPress>,
    /// Rich key press events carrying hardware [`PhysicalKey`] scancodes and auto-repeat flags.
    pub key_events: Vec<KeyEvent>,
    pub keys_up: Vec<Key>,
    /// Hardware [`PhysicalKey`] scancodes released this frame.
    pub keys_up_codes: Vec<PhysicalKey>,
    pub text: String,
    pub paste: Option<String>,
    pub clipboard: Option<String>,
    /// `true` when this frame delivers the response to an on-demand `Ui::request_clipboard`
    /// (even if `clipboard` is `None` because the OS clipboard is empty or non-text).
    pub clipboard_ready: bool,
    pub ime: Vec<Ime>,
    pub trail: Vec<Vec2>,
    /// An OS file drag over the window this frame; `None` leaves the last one standing.
    pub files: Option<FileDrag>,
    /// Outbound OS file-drag lifecycle events delivered this frame.
    pub outbound_drags: Vec<OutboundDragEvent>,
    /// True when `wheel` came from OS-synthesized inertial momentum coasting (e.g. macOS trackpad
    /// `momentumPhase != None` after fingers lift). Scroll containers still coast smoothly, while
    /// parameter controls (`Ui::wheel`) ignore momentum so coasting never spins knobs.
    pub wheel_momentum: bool,
    /// True when the OS inverts scroll direction ("Natural scrolling" on macOS).
    pub wheel_inverted: bool,
    /// Ordered pointer-cancellation barrier: cancels active capture/drag/focus at this exact point
    /// in the input stream without fabricating a click release or discarding unrelated events.
    pub pointer_cancel: bool,
}

impl Input {
    /// Canonical key press events for this frame.
    ///
    /// Prefers [`Self::key_events`] whenever populated; otherwise promotes legacy [`Self::keys`]
    /// entries so `keys` and `key_events` can never diverge.
    #[must_use]
    pub fn resolved_key_events(&self) -> Vec<KeyEvent> {
        if !self.key_events.is_empty() {
            self.key_events.clone()
        } else {
            self.keys.iter().copied().map(KeyEvent::from).collect()
        }
    }
}

/// Terminal outcome of an outbound OS file drag started via `Ui::drag_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundDragOutcome {
    Copied,
    Cancelled,
    Rejected,
    Indeterminate,
    Failed(String),
}

/// Lifecycle event for an outbound OS file drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundDragEvent {
    Started,
    Finished(OutboundDragOutcome),
}

/// Inbound OS file drag state over the window (`dropped` false while hovering, true on drop).
/// Platforms that only resolve file paths on Drop (Linux X11/Wayland, Win32 `DragEnter`) set
/// `hovering = true` while `paths` is still empty; a default
/// (`!hovering && !dropped && paths.is_empty()`) clears the active drag on Leave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDrag {
    pub paths: Vec<std::path::PathBuf>,
    pub dropped: bool,
    pub hovering: bool,
}
impl FileDrag {
    #[must_use]
    pub fn hover(paths: Vec<std::path::PathBuf>) -> Self {
        Self {
            paths,
            dropped: false,
            hovering: true,
        }
    }
    #[must_use]
    pub fn drop(paths: Vec<std::path::PathBuf>) -> Self {
        Self {
            paths,
            dropped: true,
            hovering: false,
        }
    }
    #[must_use]
    pub fn leave() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.hovering || self.dropped || !self.paths.is_empty()
    }
}
impl From<PointerInput> for Input {
    fn from(pointer: PointerInput) -> Self {
        Self {
            pointer,
            ..Self::default()
        }
    }
}

/// The pointer, buttons and modifiers a host carries between platform events. Each event becomes one [`Input`],
/// so every host (native editor, browser) turns events into frames the same way.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InputState {
    pub pos: Option<Vec2>,
    pub buttons: Buttons,
    pub mods: Mods,
}
impl InputState {
    fn pointer(&self) -> PointerInput {
        PointerInput {
            pos: self.pos,
            down: self.buttons,
            mods: self.mods,
            ..PointerInput::default()
        }
    }
    pub fn moved(&mut self, pos: Vec2, mods: Mods) -> Input {
        (self.pos, self.mods) = (Some(pos), mods);
        self.pointer().into()
    }
    pub fn button(&mut self, b: Button, down: bool, pos: Vec2, mods: Mods) -> Input {
        (self.pos, self.mods, self.buttons) = (Some(pos), mods, self.buttons.set(b, down));
        let p = self.pointer();
        if down {
            PointerInput {
                pressed: Some(b),
                ..p
            }
            .into()
        } else {
            PointerInput {
                released: Some(b),
                ..p
            }
            .into()
        }
    }
    #[must_use]
    pub fn entered(&self) -> Input {
        self.pointer().into()
    }
    pub fn left(&mut self) -> Input {
        self.pos = None;
        self.pointer().into()
    }
    pub fn wheel(&mut self, delta: Vec2, mods: Mods) -> Input {
        self.wheel_with_meta(delta, mods, false, false)
    }

    pub fn wheel_with_meta(
        &mut self,
        delta: Vec2,
        mods: Mods,
        wheel_momentum: bool,
        wheel_inverted: bool,
    ) -> Input {
        self.mods = mods;
        Input {
            pointer: self.pointer(),
            wheel: delta,
            wheel_momentum,
            wheel_inverted,
            ..Input::default()
        }
    }
    /// A key press. `text` is what it types, dropped under Ctrl/Cmd (except AltGr `Ctrl+Alt`
    /// printable text); `paste` is the clipboard an accelerator pasted.
    pub fn key(
        &mut self,
        key: Option<Key>,
        text: String,
        mods: Mods,
        paste: Option<String>,
    ) -> Input {
        self.key_event(key, None, text, mods, false, paste)
    }
    /// A key press carrying hardware [`PhysicalKey`] scancode and OS auto-repeat metadata.
    pub fn key_event(
        &mut self,
        key: Option<Key>,
        code: Option<PhysicalKey>,
        text: String,
        mods: Mods,
        repeat: bool,
        paste: Option<String>,
    ) -> Input {
        self.mods = mods;
        let text = if mods.meta || (mods.ctrl && !mods.alt) {
            String::new()
        } else if mods.ctrl && mods.alt {
            // AltGr arrives as Ctrl+Alt on Windows; keep printable text, drop control bytes.
            if text.chars().all(|c| !c.is_control()) {
                text
            } else {
                String::new()
            }
        } else {
            text
        };
        Input {
            pointer: self.pointer(),
            key_events: key
                .map(|key| {
                    vec![KeyEvent {
                        key,
                        code,
                        mods,
                        repeat,
                    }]
                })
                .unwrap_or_default(),
            text,
            paste,
            ..Input::default()
        }
    }
    /// A key release, carrying the released key so `Ui` can track held keys accurately.
    pub fn key_up(&mut self, key: Option<Key>, mods: Mods) -> Input {
        self.key_up_event(key, None, mods)
    }
    /// A key release carrying both logical [`Key`] and hardware [`PhysicalKey`] scancode.
    pub fn key_up_event(
        &mut self,
        key: Option<Key>,
        code: Option<PhysicalKey>,
        mods: Mods,
    ) -> Input {
        self.mods = mods;
        Input {
            pointer: self.pointer(),
            keys_up: key.into_iter().collect(),
            keys_up_codes: code.into_iter().collect(),
            ..Input::default()
        }
    }
    /// An outbound OS file-drag lifecycle event.
    #[must_use]
    pub fn outbound_drag(&self, event: OutboundDragEvent) -> Input {
        Input {
            pointer: self.pointer(),
            outbound_drags: vec![event],
            ..Input::default()
        }
    }
    /// Delivers the OS clipboard response for an on-demand `Ui::request_clipboard` request,
    /// preserving current pointer position, held buttons, and modifiers.
    #[must_use]
    pub fn clipboard(&self, text: Option<String>) -> Input {
        Input {
            pointer: self.pointer(),
            clipboard: text,
            clipboard_ready: true,
            ..Input::default()
        }
    }
    /// OS IME composition/commit/clear events, preserving pointer position, held buttons, and modifiers.
    #[must_use]
    pub fn ime(&self, ime: Vec<Ime>) -> Input {
        Input {
            pointer: self.pointer(),
            ime,
            ..Input::default()
        }
    }
    /// An inbound OS file-drag event, preserving held buttons and modifiers.
    #[must_use]
    pub fn files(&self, pos: Option<Vec2>, files: Option<FileDrag>) -> Input {
        let mut pointer = self.pointer();
        if pos.is_some() {
            pointer.pos = pos;
        }
        Input {
            pointer,
            files,
            ..Input::default()
        }
    }
    /// Cancels active pointer capture/held buttons without fabricating a click release.
    pub fn cancel_pointer(&mut self) -> Input {
        self.buttons = Buttons::default();
        Input {
            pointer: self.pointer(),
            pointer_cancel: true,
            ..Input::default()
        }
    }
    #[must_use]
    pub fn paste(&self, text: String) -> Input {
        Input {
            pointer: self.pointer(),
            paste: Some(text),
            ..Input::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edit {
    Begin,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Axis {
    X,
    Y,
}

type Payload = Box<dyn Any + Send>;

/// One pointer press, from down to the next press: who owns it, which button
/// initiated it, the modifiers held on press, how far it has travelled, and
/// the payload `start_drag` attached. Travel, button, and press modifiers stay
/// readable on the release frame; the payload moves to the drop on release.
#[derive(Default)]
pub struct Gesture {
    owner: Option<Id>,
    button: Option<Button>,
    press_mods: Mods,
    held: bool,
    total: Vec2,
    shifted: Vec2,
    max_excursion: f32,
    dragged: bool,
    payload: Option<Payload>,
    dropped: Option<(Id, Payload)>,
}
impl std::fmt::Debug for Gesture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gesture")
            .field("owner", &self.owner)
            .field("button", &self.button)
            .field("press_mods", &self.press_mods)
            .field("held", &self.held)
            .field("total", &self.total)
            .field("dragged", &self.dragged)
            .finish_non_exhaustive()
    }
}
impl Gesture {
    /// A frame starts: a drop not taken on its own frame is gone.
    pub fn new_frame(&mut self) {
        self.dropped = None;
    }
    /// Starts a primary-button gesture owned by `owner`.
    pub fn press(&mut self, owner: impl Into<Id>) {
        self.press_with(owner, Button::Primary, Mods::default());
    }
    /// Starts a gesture owned by `owner`, initiated by `button` with `mods` held.
    pub fn press_with(&mut self, owner: impl Into<Id>, button: Button, mods: Mods) {
        *self = Self {
            owner: Some(owner.into()),
            button: Some(button),
            press_mods: mods,
            held: true,
            ..Self::default()
        };
    }
    /// The held pointer moved by `d`; `shift` marks the stretch that `fine` later scales.
    pub fn travel(&mut self, d: Vec2, shift: bool) {
        if !self.held {
            return;
        }
        (self.total.x, self.total.y) = (self.total.x + d.x, self.total.y + d.y);
        if shift {
            (self.shifted.x, self.shifted.y) = (self.shifted.x + d.x, self.shifted.y + d.y);
        }
        self.record_excursion(self.total.len());
    }
    /// Advances travel across coalesced intermediate pointer samples (`trail`) ending at `cur`,
    /// recording the maximum excursion from press origin so out-and-back moves still classify as drags.
    pub fn travel_trail(&mut self, prev: Vec2, trail: &[Vec2], cur: Vec2, shift: bool) {
        if !self.held {
            return;
        }
        let mut last = prev;
        for p in trail.iter().copied().chain(std::iter::once(cur)) {
            let d = Vec2::new(p.x - last.x, p.y - last.y);
            if d.x != 0.0 || d.y != 0.0 {
                self.travel(d, shift);
                last = p;
            }
        }
    }
    /// Records an observed Euclidean excursion from the press origin (used for drag/click classification).
    #[inline]
    pub fn record_excursion(&mut self, dist: f32) {
        if dist.is_finite() {
            self.max_excursion = self.max_excursion.max(dist);
            self.dragged |= self.max_excursion > DRAG_THRESHOLD;
        }
    }
    /// Maximum Euclidean distance reached from press origin during the active or most recently released gesture.
    #[inline]
    #[must_use]
    pub const fn max_excursion(&self) -> f32 {
        self.max_excursion
    }
    /// Whether the active or most recently released gesture ever exceeded [`DRAG_THRESHOLD`].
    #[inline]
    #[must_use]
    pub const fn ever_dragged(&self) -> bool {
        self.dragged
    }
    /// The press ended over `over`: a carried payload becomes that target's drop.
    pub fn release(&mut self, over: Option<Id>) {
        self.held = false;
        if let (Some(p), Some(t)) = (self.payload.take(), over) {
            self.dropped = Some((t, p));
        }
    }
    /// The gesture was cancelled (Escape, focus loss): nothing lands.
    pub fn cancel(&mut self) {
        (self.held, self.payload, self.button) = (false, None, None);
    }
    #[inline]
    fn owns(&self, id: Id) -> bool {
        self.owner == Some(id)
    }
    /// The button that initiated the active or most recently released gesture; `None` before any press or after [`Self::cancel`].
    #[inline]
    #[must_use]
    pub const fn button(&self) -> Option<Button> {
        self.button
    }
    /// The button currently holding an active gesture, or `None` once released or cancelled.
    #[inline]
    #[must_use]
    pub const fn held_button(&self) -> Option<Button> {
        if self.held { self.button } else { None }
    }
    /// The button that initiated `id`'s active or most recently released gesture.
    #[inline]
    #[must_use]
    pub fn button_of(&self, id: impl Into<Id>) -> Option<Button> {
        self.owns(id.into()).then_some(self.button).flatten()
    }
    /// The keyboard modifiers held when `id`'s active or most recently released gesture began.
    #[inline]
    #[must_use]
    pub fn press_mods(&self, id: impl Into<Id>) -> Option<Mods> {
        (self.owns(id.into()) && self.button.is_some()).then_some(self.press_mods)
    }
    /// Whether `id` owns a held press that has moved past [`DRAG_THRESHOLD`].
    #[must_use]
    pub fn dragged(&self, id: impl Into<Id>) -> bool {
        self.held && self.dragged && self.owns(id.into())
    }
    /// Whether `id` owns a held press initiated by `button` that has moved past [`DRAG_THRESHOLD`].
    #[must_use]
    pub fn dragged_with(&self, id: impl Into<Id>, button: Button) -> bool {
        self.dragged(id) && self.button == Some(button)
    }
    /// Travel of `id`'s press with `fine` applied only to the stretches moved under Shift.
    #[must_use]
    pub fn travel_of(&self, id: impl Into<Id>, fine: f32) -> Vec2 {
        if !self.owns(id.into()) {
            return Vec2::ZERO;
        }
        Vec2::new(
            self.total.x - self.shifted.x * (1.0 - fine),
            self.total.y - self.shifted.y * (1.0 - fine),
        )
    }
    /// The axis `id`'s drag travelled furthest along; `None` until it moves.
    #[must_use]
    pub fn axis(&self, id: impl Into<Id>) -> Option<Axis> {
        let d = self.total;
        (self.dragged(id) && (d.x != 0.0 || d.y != 0.0)).then(|| {
            if d.x.abs() >= d.y.abs() {
                Axis::X
            } else {
                Axis::Y
            }
        })
    }
    /// Attach `payload` to the press `id` holds. Returns whether it was attached; a later call replaces it.
    pub fn carry(&mut self, id: impl Into<Id>, payload: Payload) -> bool {
        let ok = self.held && self.owns(id.into());
        if ok {
            self.payload = Some(payload);
        }
        ok
    }
    #[must_use]
    pub fn carried<T: Any>(&self) -> Option<&T> {
        self.payload.as_ref().filter(|_| self.held)?.downcast_ref()
    }
    /// Take the drop if `accepts(target)` and it holds a `T`; another type stays for the next asker.
    pub fn take_drop<T: Any>(&mut self, accepts: impl FnOnce(Id) -> bool) -> Option<T> {
        let (target, payload) = self.dropped.take()?;
        if !accepts(target) || !payload.is::<T>() {
            self.dropped = Some((target, payload));
            return None;
        }
        payload.downcast().ok().map(|b| *b)
    }
}

/// The nearest named ancestor of every named element in the last paint.
#[derive(Debug, Default)]
pub struct Ancestry {
    parent: HashMap<Id, Id>,
}
impl Ancestry {
    pub fn clear(&mut self) {
        self.parent.clear();
    }
    pub fn link(&mut self, child: impl Into<Id>, parent: impl Into<Id>) {
        self.parent.insert(child.into(), parent.into());
    }
    /// The nearest named element around `child`.
    #[must_use]
    pub fn parent(&self, child: Id) -> Option<Id> {
        self.parent.get(&child).copied()
    }
    /// Whether `key` is `group` or nested under it. Bounded walk: a cycle from duplicated ids ends it.
    #[must_use]
    pub fn within(&self, key: Option<Id>, group: impl Into<Id>) -> bool {
        let group = group.into();
        let mut at = key;
        for _ in 0..=self.parent.len() {
            match at {
                Some(k) if k == group => return true,
                Some(k) => at = self.parent.get(&k).copied(),
                None => return false,
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn travel_splits_fine_stretch_and_threshold_marks_drag() {
        let moves = [
            (Vec2::new(1.0, 0.5), false),
            (Vec2::new(2.0, -0.5), true),
            (Vec2::new(6.0, 1.0), false),
        ];
        let mut g = Gesture::default();
        g.press("k");
        let (mut tot, mut sh, mut past) = (Vec2::ZERO, Vec2::ZERO, false);
        for (d, shift) in moves {
            g.travel(d, shift);
            (tot.x, tot.y) = (tot.x + d.x, tot.y + d.y);
            if shift {
                (sh.x, sh.y) = (sh.x + d.x, sh.y + d.y);
            }
            past |= tot.len() > DRAG_THRESHOLD;
            assert_eq!(g.dragged("k"), past);
            for fine in [0.0, FINE_DRAG, 1.0] {
                let t = g.travel_of("k", fine);
                assert!(
                    (t.x - (tot.x - sh.x + sh.x * fine)).abs() < 1e-5
                        && (t.y - (tot.y - sh.y + sh.y * fine)).abs() < 1e-5
                );
            }
        }
        assert_eq!(
            g.axis("k"),
            Some(if tot.x.abs() >= tot.y.abs() {
                Axis::X
            } else {
                Axis::Y
            })
        );
        assert_eq!(g.travel_of("other", 1.0), Vec2::ZERO);
    }

    #[test]
    fn drop_is_delivered_once_to_an_accepting_target_of_its_type() {
        let mut g = Gesture::default();
        g.press("src");
        assert!(
            !g.carry("elsewhere", Box::new(7_u32)),
            "only the owner carries"
        );
        assert!(g.carry("src", Box::new(7_u32)));
        assert_eq!(g.carried::<u32>(), Some(&7));
        g.release(Some("dst".into()));
        assert_eq!(g.carried::<u32>(), None, "released: nothing in flight");
        assert_eq!(
            g.take_drop::<String>(|_| true),
            None,
            "wrong type leaves it"
        );
        assert_eq!(
            g.take_drop::<u32>(|t| t == "nope"),
            None,
            "refusing target leaves it"
        );
        assert_eq!(g.take_drop::<u32>(|t| t == "dst"), Some(7));
        assert_eq!(g.take_drop::<u32>(|_| true), None, "exactly once");
        g.press("src");
        g.carry("src", Box::new(1_u32));
        g.cancel();
        g.release(Some("dst".into()));
        assert_eq!(
            g.take_drop::<u32>(|_| true),
            None,
            "cancelled gesture drops nothing"
        );
    }

    #[test]
    fn ancestry_walks_named_parents_and_survives_cycles() {
        let mut a = Ancestry::default();
        let chain = ["leaf", "mid", "root"];
        for w in chain.windows(2) {
            a.link(w[0], w[1]);
        }
        for (i, k) in chain.iter().enumerate() {
            for (j, g) in chain.iter().enumerate() {
                assert_eq!(a.within(Some(Id::of(k)), *g), j >= i, "{k} in {g}");
            }
        }
        assert!(
            !a.within(Some(Id::of("leaf")), "lea"),
            "prefix is not ancestry"
        );
        a.link("root", "leaf");
        assert!(
            !a.within(Some(Id::of("leaf")), "absent"),
            "cycle terminates"
        );
    }

    #[test]
    fn ime_and_files_preserve_pointer_state_and_cancel_clears_buttons() {
        let mut st = InputState::default();
        let mods = Mods {
            shift: true,
            ctrl: false,
            alt: true,
            meta: false,
        };
        let _ = st.button(Button::Primary, true, Vec2::new(42.0, 17.0), mods);
        let ime_in = st.ime(vec![Ime::Preedit("ni".into())]);
        assert_eq!(ime_in.pointer.pos, Some(Vec2::new(42.0, 17.0)));
        assert_eq!(ime_in.pointer.down, Buttons::PRIMARY);
        assert_eq!(ime_in.pointer.mods, mods);
        assert_eq!(ime_in.ime, vec![Ime::Preedit("ni".into())]);

        let file_in = st.files(Some(Vec2::new(10.0, 20.0)), Some(FileDrag::default()));
        assert_eq!(file_in.pointer.pos, Some(Vec2::new(10.0, 20.0)));
        assert_eq!(file_in.pointer.down, Buttons::PRIMARY);
        assert_eq!(file_in.pointer.mods, mods);

        let cancelled = st.cancel_pointer();
        assert!(cancelled.pointer.down.is_empty());
        assert!(
            cancelled.pointer_cancel,
            "cancel_pointer must mark an ordered cancel barrier"
        );
        assert_eq!(
            cancelled.pointer.released, None,
            "cancel must not fabricate a click release"
        );
        assert_eq!(cancelled.pointer.pos, Some(Vec2::new(42.0, 17.0)));
        assert!(st.buttons.is_empty());
    }

    #[test]
    fn paste_and_clipboard_channels_stay_disjoint() {
        let mut st = InputState::default();
        let paste_in = st.paste("hello".into());
        assert_eq!(paste_in.paste.as_deref(), Some("hello"));
        assert_eq!(paste_in.clipboard, None);
        assert!(!paste_in.clipboard_ready);

        let key_paste = st.key_event(
            Some(Key::Char('v')),
            None,
            String::new(),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            false,
            Some("sync-paste".into()),
        );
        assert_eq!(key_paste.paste.as_deref(), Some("sync-paste"));
        assert_eq!(key_paste.clipboard, None);
        assert!(!key_paste.clipboard_ready);

        let clip_in = st.clipboard(Some("clip-read".into()));
        assert_eq!(clip_in.clipboard.as_deref(), Some("clip-read"));
        assert!(clip_in.clipboard_ready);
        assert_eq!(clip_in.paste, None);
    }

    #[test]
    fn altgr_preserves_printable_text_without_leaking_ctrl_or_meta() {
        let mut st = InputState::default();
        let altgr = Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        };
        let ctrl_only = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let meta_altgr = Mods {
            ctrl: true,
            alt: true,
            meta: true,
            ..Mods::default()
        };

        for ch in ["@", "€", "{", "}", "[", "]", "\\", "~"] {
            let inp = st.key(Some(Key::Char('q')), ch.into(), altgr, None);
            assert_eq!(inp.text, ch, "AltGr must preserve printable {ch:?}");
        }
        let ctrl_alt_ctl = st.key(Some(Key::Char('c')), "\x03".into(), altgr, None);
        assert!(
            ctrl_alt_ctl.text.is_empty(),
            "Ctrl+Alt control byte must still be dropped"
        );
        let ctrl_alt_mixed = st.key(Some(Key::Char('a')), "a\x03".into(), altgr, None);
        assert!(
            ctrl_alt_mixed.text.is_empty(),
            "Ctrl+Alt mixed control string must be dropped"
        );
        let pure_ctrl = st.key(Some(Key::Char('c')), "c".into(), ctrl_only, None);
        assert!(pure_ctrl.text.is_empty(), "pure Ctrl must drop text");
        let meta = st.key(Some(Key::Char('q')), "@".into(), meta_altgr, None);
        assert!(meta.text.is_empty(), "Meta must always drop text");
    }

    #[test]
    fn mods_command_is_os_appropriate_and_excludes_altgr() {
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let meta = Mods {
            meta: true,
            ..Mods::default()
        };
        let altgr = Mods {
            ctrl: true,
            alt: true,
            ..Mods::default()
        };
        let meta_alt = Mods {
            meta: true,
            alt: true,
            ..Mods::default()
        };

        assert!(
            meta.command_for_os(true),
            "macOS command_for_os must accept Meta/Cmd"
        );
        assert!(
            !ctrl.command_for_os(true),
            "macOS command_for_os must reject Ctrl"
        );
        assert!(
            ctrl.command_for_os(false),
            "non-macOS command_for_os must accept Ctrl"
        );
        assert!(
            !meta.command_for_os(false),
            "non-macOS command_for_os must reject Meta/Super"
        );
        assert!(!altgr.command_for_os(true) && !altgr.command_for_os(false));
        assert!(!meta_alt.command_for_os(true) && !meta_alt.command_for_os(false));

        if cfg!(target_os = "macos") {
            assert!(meta.command(), "macOS command must accept Meta/Cmd");
            assert!(!ctrl.command(), "macOS command must reject Ctrl");
        } else {
            assert!(ctrl.command(), "non-macOS command must accept Ctrl");
            assert!(!meta.command(), "non-macOS command must reject Meta/Super");
        }
        assert!(!altgr.command(), "AltGr (Ctrl+Alt) must never be a command");
        assert!(!meta_alt.command(), "Meta+Alt must never be a command");
    }

    #[test]
    fn input_state_key_event_preserves_physical_key_and_repeat_metadata() {
        let mut st = InputState::default();
        let mods = Mods {
            shift: true,
            ..Mods::default()
        };
        let initial = st.key_event(
            Some(Key::Char('w')),
            Some(PhysicalKey::KeyZ),
            "W".into(),
            mods,
            false,
            None,
        );
        assert!(
            initial.keys.is_empty(),
            "InputState::key_event writes only canonical key_events"
        );
        assert_eq!(
            initial.key_events,
            vec![KeyEvent {
                key: Key::Char('w'),
                code: Some(PhysicalKey::KeyZ),
                mods,
                repeat: false,
            }]
        );
        assert_eq!(initial.resolved_key_events(), initial.key_events);
        assert_eq!(initial.text, "W");

        // Legacy struct-literal callers populating only `Input.keys` still promote cleanly.
        let legacy = Input {
            keys: vec![KeyPress {
                key: Key::Enter,
                mods,
            }],
            ..Input::default()
        };
        assert_eq!(
            legacy.resolved_key_events(),
            vec![KeyEvent::new(Key::Enter, mods)]
        );

        let repeated = st.key_event(
            Some(Key::Char('w')),
            Some(PhysicalKey::KeyZ),
            "W".into(),
            mods,
            true,
            None,
        );
        assert_eq!(repeated.key_events.len(), 1);
        assert!(repeated.key_events[0].repeat);
        assert_eq!(repeated.key_events[0].code, Some(PhysicalKey::KeyZ));

        let released = st.key_up_event(Some(Key::Char('w')), Some(PhysicalKey::KeyZ), mods);
        assert_eq!(released.keys_up, vec![Key::Char('w')]);
        assert_eq!(released.keys_up_codes, vec![PhysicalKey::KeyZ]);

        let converted = KeyEvent::from(KeyPress {
            key: Key::Space,
            mods,
        });
        assert_eq!(converted.code, None);
        assert!(!converted.repeat);
        assert_eq!(
            KeyPress::from(converted),
            KeyPress {
                key: Key::Space,
                mods
            }
        );
    }

    #[test]
    fn buttons_mask_helpers_compose_and_convert() {
        assert!(Buttons::NONE.is_empty());
        assert_eq!(Buttons::NONE.to_bits(), 0);
        assert_eq!(Buttons::PRIMARY.to_bits(), 0b001);
        assert_eq!(Buttons::SECONDARY.to_bits(), 0b010);
        assert_eq!(Buttons::MIDDLE.to_bits(), 0b100);
        assert_eq!(Buttons::ALL.to_bits(), 0b111);

        let pm = Button::Primary | Button::Middle;
        assert!(pm.contains(Button::Primary));
        assert!(!pm.contains(Button::Secondary));
        assert!(pm.contains(Button::Middle));
        assert_eq!(pm, Buttons::PRIMARY | Buttons::MIDDLE);
        assert_eq!(pm, Buttons::PRIMARY.with(Button::Middle));
        assert_eq!(pm.without(Button::Primary), Buttons::from(Button::Middle));
        assert_eq!(Button::Secondary | pm, Buttons::ALL);
    }

    #[test]
    fn gesture_tracks_any_button_press_mods_release_and_cancel() {
        for button in [Button::Primary, Button::Secondary, Button::Middle] {
            let mods = Mods {
                shift: button == Button::Middle,
                ctrl: button == Button::Secondary,
                alt: button == Button::Primary,
                meta: false,
            };
            let mut g = Gesture::default();
            g.press_with("pad", button, mods);
            assert_eq!(g.button(), Some(button));
            assert_eq!(g.held_button(), Some(button));
            assert_eq!(g.button_of("pad"), Some(button));
            assert_eq!(g.button_of("other"), None);
            assert_eq!(g.press_mods("pad"), Some(mods));
            assert_eq!(g.press_mods("other"), None);
            assert!(!g.dragged_with("pad", button));

            g.travel(Vec2::new(DRAG_THRESHOLD + 2.0, 0.0), false);
            assert!(g.dragged("pad"));
            assert!(g.dragged_with("pad", button));
            for other in [Button::Primary, Button::Secondary, Button::Middle] {
                if other != button {
                    assert!(!g.dragged_with("pad", other));
                }
            }

            // Release preserves button_of, press_mods, and travel_of for the release frame,
            // while clearing held_button and dragged state.
            g.release(Some(Id::of("dst")));
            assert_eq!(g.held_button(), None);
            assert!(!g.dragged("pad"));
            assert!(!g.dragged_with("pad", button));
            assert_eq!(g.button(), Some(button));
            assert_eq!(g.button_of("pad"), Some(button));
            assert_eq!(g.press_mods("pad"), Some(mods));
            assert_eq!(
                g.travel_of("pad", 1.0),
                Vec2::new(DRAG_THRESHOLD + 2.0, 0.0)
            );

            // Cancel clears button, held_button, press_mods, and any carried payload.
            g.press_with("pad", button, mods);
            assert!(g.carry("pad", Box::new(99_u32)));
            g.cancel();
            assert_eq!(g.held_button(), None);
            assert_eq!(g.button(), None);
            assert_eq!(g.button_of("pad"), None);
            assert_eq!(g.press_mods("pad"), None);
            assert_eq!(g.carried::<u32>(), None);
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(10)]
    fn prove_altgr_delivered_without_ctrl_leak() {
        let ch1: char = kani::any();
        let has_ch2: bool = kani::any();
        let ch2: char = kani::any();
        let mods = Mods {
            shift: kani::any(),
            ctrl: kani::any(),
            alt: kani::any(),
            meta: kani::any(),
        };
        let key = if kani::any() {
            Some(Key::Char(ch1))
        } else {
            None
        };

        let mut buf1 = [0u8; 4];
        let mut buf2 = [0u8; 4];
        let s1: &str = ch1.encode_utf8(&mut buf1);
        let mut text = String::from(s1);
        if has_ch2 {
            let s2: &str = ch2.encode_utf8(&mut buf2);
            text.push_str(s2);
        }
        let expected = text.clone();
        let all_printable = !ch1.is_control() && (!has_ch2 || !ch2.is_control());

        let mut state = InputState::default();
        let input = state.key(key, text, mods, None);

        if mods.meta || (mods.ctrl && !mods.alt) {
            assert!(input.text.is_empty());
        } else if mods.ctrl && mods.alt {
            if all_printable {
                assert!(input.text == expected);
            } else {
                assert!(input.text.is_empty());
            }
        } else {
            assert!(input.text == expected);
        }
    }
}
