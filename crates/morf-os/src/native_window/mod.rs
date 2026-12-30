//! Zero-dependency native OS windowing, input, IME, and pixel presentation
//! (Linux X11/Wayland, Win32, AppKit, Headless).

use std::ffi::c_void;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod dock;
pub use dock::{TopLevelKind, WindowOpenOptions, WindowResizeLimits};

#[cfg(not(target_arch = "wasm32"))]
mod dnd_outbound;
mod headless;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_access;
#[cfg(any(target_os = "macos", test))]
mod macos_logic;
#[cfg(target_os = "macos")]
pub(crate) use macos::{
    high_contrast as macos_high_contrast, reduced_motion as macos_reduced_motion,
};
/// Declares a Linux `dlsym`-resolved symbol table struct and its `unsafe fn load(lib)` loader
/// from one definition, without closing `lib` on error.
#[cfg(target_os = "linux")]
macro_rules! linux_symbols {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($entries:tt)*
        }
    ) => {
        linux_symbols!(@parse lib [$(#[$meta])*] $vis $name [] [] $($entries)*);
    };

    (
        @parse $lib:ident [$(#[$meta:meta])*] $vis:vis $name:ident
        [$($fields:tt)*]
        [$($inits:tt)*]
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $($fields)*
        }

        impl $name {
            /// Resolves every declared symbol from `lib` without calling `dlclose` on error.
            ///
            /// # Safety
            /// `lib` must be a valid non-null handle returned by `dlopen`, and each declared
            /// signature must match the exported ABI of its symbol.
            #[allow(dead_code)]
            unsafe fn load(
                $lib: $crate::native_window::linux_sys::Ptr,
            ) -> Result<Self, $crate::native_window::WindowError> {
                Ok(Self {
                    $($inits)*
                })
            }
        }
    };

    (
        @parse $lib:ident $meta:tt $vis:vis $name:ident
        [$($fields:tt)*]
        [$($inits:tt)*]
        required data $fvis:vis $field:ident = $sym:literal;
        $($rest:tt)*
    ) => {
        linux_symbols!(
            @parse $lib $meta $vis $name
            [$($fields)* $fvis $field: *const std::ffi::c_void,]
            [$($inits)* $field: {
                let p = unsafe {
                    $crate::native_window::linux_sys::dlsym(
                        $lib,
                        concat!($sym, "\0").as_ptr().cast(),
                    )
                };
                if p.is_null() {
                    return Err($crate::native_window::WindowError::LibraryUnavailable($sym));
                }
                p.cast_const()
            },]
            $($rest)*
        );
    };

    (
        @parse $lib:ident $meta:tt $vis:vis $name:ident
        [$($fields:tt)*]
        [$($inits:tt)*]
        optional data $fvis:vis $field:ident = $sym:literal;
        $($rest:tt)*
    ) => {
        linux_symbols!(
            @parse $lib $meta $vis $name
            [$($fields)* $fvis $field: *const std::ffi::c_void,]
            [$($inits)* $field: unsafe {
                $crate::native_window::linux_sys::dlsym(
                    $lib,
                    concat!($sym, "\0").as_ptr().cast(),
                )
            }
            .cast_const(),]
            $($rest)*
        );
    };

    (
        @parse $lib:ident $meta:tt $vis:vis $name:ident
        [$($fields:tt)*]
        [$($inits:tt)*]
        required $fvis:vis $field:ident : $ty:ty = $sym:literal;
        $($rest:tt)*
    ) => {
        linux_symbols!(
            @parse $lib $meta $vis $name
            [$($fields)* $fvis $field: $ty,]
            [$($inits)* $field: {
                let p = unsafe {
                    $crate::native_window::linux_sys::dlsym(
                        $lib,
                        concat!($sym, "\0").as_ptr().cast(),
                    )
                };
                if p.is_null() {
                    return Err($crate::native_window::WindowError::LibraryUnavailable($sym));
                }
                unsafe { std::mem::transmute::<$crate::native_window::linux_sys::Ptr, $ty>(p) }
            },]
            $($rest)*
        );
    };

    (
        @parse $lib:ident $meta:tt $vis:vis $name:ident
        [$($fields:tt)*]
        [$($inits:tt)*]
        optional $fvis:vis $field:ident : $ty:ty = $sym:literal $(| $fallback:literal)?;
        $($rest:tt)*
    ) => {
        linux_symbols!(
            @parse $lib $meta $vis $name
            [$($fields)* $fvis $field: Option<$ty>,]
            [$($inits)* $field: {
                let p = unsafe {
                    $crate::native_window::linux_sys::dlsym(
                        $lib,
                        concat!($sym, "\0").as_ptr().cast(),
                    )
                };
                $(
                    let p = if p.is_null() {
                        unsafe {
                            $crate::native_window::linux_sys::dlsym(
                                $lib,
                                concat!($fallback, "\0").as_ptr().cast(),
                            )
                        }
                    } else {
                        p
                    };
                )?
                if p.is_null() {
                    None
                } else {
                    Some(unsafe {
                        std::mem::transmute::<$crate::native_window::linux_sys::Ptr, $ty>(p)
                    })
                }
            },]
            $($rest)*
        );
    };
}

#[forbid(unsafe_code)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) mod dib;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod wayland_input;
#[cfg(target_os = "windows")]
mod win32;
#[cfg(target_os = "windows")]
mod win32_access;
#[cfg(target_os = "windows")]
pub(crate) use win32::{
    high_contrast as win32_high_contrast, reduced_motion as win32_reduced_motion,
    under_wine as win32_under_wine,
};
#[cfg(target_os = "linux")]
mod x11;

use headless::HeadlessState;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ParentWindow {
    X11(u32),
    Wayland(usize),
    WaylandOnDisplay {
        display: usize,
        surface: usize,
    },
    /// CLAP nested Wayland. Opening consumes the descriptor even on error.
    /// Copies do not duplicate ownership. Open once with a live C string or use
    /// the Linux owned-socket constructor to avoid raw transfers.
    WaylandNested {
        socket: i32,
        token: usize,
    },
    Win32(usize),
    AppKit(usize),
    Headless,
}

/// Zero-unsafe, cross-platform native surface handle exposed by [`NativeWindow::raw_surface_handle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawSurfaceHandle {
    Xlib { display: usize, window: u64 },
    Wayland { display: usize, surface: usize },
    Metal { ns_view: usize },
    Win32 { hinstance: usize, hwnd: usize },
}

impl ParentWindow {
    pub fn from_win32_hwnd(hwnd: *mut c_void) -> Self {
        Self::Win32(hwnd as usize)
    }
    pub fn from_ns_view(view: *mut c_void) -> Self {
        Self::AppKit(view as usize)
    }
    pub fn from_wl_surface(surface: *mut c_void) -> Self {
        Self::Wayland(surface as usize)
    }
    pub fn from_wl_display_and_surface(display: *mut c_void, surface: *mut c_void) -> Self {
        Self::WaylandOnDisplay {
            display: display as usize,
            surface: surface as usize,
        }
    }
    /// From `RawWindowHandle::WaylandNested`: `token` is null or a C string valid for the `open` call.
    pub fn from_wayland_nested(socket: i32, token: *const std::ffi::c_char) -> Self {
        Self::WaylandNested {
            socket,
            token: token as usize,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowError {
    LibraryUnavailable(&'static str),
    DisplayOpenFailed,
    WindowCreateFailed,
    InvalidDimensions,
    PresentFailed,
}
impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for WindowError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl NativeMods {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeKey {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Delete,
    Insert,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    /// Function key (`1..=12` for `F1..=F12`).
    F(u8),
    Unknown(u32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NativeCursor {
    #[default]
    Default,
    Pointer,
    Text,
    Grab,
    Grabbing,
    EwResize,
    NsResize,
    NwseResize,
    NeswResize,
    Crosshair,
    Move,
    NotAllowed,
}

/// Native OS Input Method Editor (IME) composition event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeImeEvent {
    /// Active composition preedit text shown inline prior to confirmation.
    Preedit(String),
    /// Confirmed UTF-8 text committed by the OS IME.
    Commit(String),
    /// Active IME composition cleared or cancelled.
    Clear,
}

/// Typed mouse / pointer button delivered by [`NativeEvent::PointerDown`] and
/// [`NativeEvent::PointerUp`]. Unknown OS button codes are dropped at the OS boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeButton {
    Primary,
    Secondary,
    Middle,
    Back,
    Forward,
}

impl NativeButton {
    const COUNT: usize = 5;

    #[must_use]
    const fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Secondary => 1,
            Self::Middle => 2,
            Self::Back => 3,
            Self::Forward => 4,
        }
    }

    #[must_use]
    const fn bit(self) -> u8 {
        1 << self.index()
    }
}

/// Bitmask of currently held [`NativeButton`]s tracked by OS window backends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", target_os = "macos", test)),
    allow(dead_code)
)]
pub(crate) struct NativeButtons(u8);

#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", target_os = "macos", test)),
    allow(dead_code)
)]
impl NativeButtons {
    pub(crate) const EMPTY: Self = Self(0);

    #[must_use]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) const fn contains(self, button: NativeButton) -> bool {
        (self.0 & button.bit()) != 0
    }

    pub(crate) const fn insert(&mut self, button: NativeButton) {
        self.0 |= button.bit();
    }

    pub(crate) const fn remove(&mut self, button: NativeButton) {
        self.0 &= !button.bit();
    }

    #[cfg(target_os = "linux")]
    pub(crate) const fn set(&mut self, button: NativeButton, down: bool) {
        if down {
            self.insert(button);
        } else {
            self.remove(button);
        }
    }

    pub(crate) const fn clear(&mut self) {
        self.0 = 0;
    }

    #[must_use]
    #[cfg(target_os = "windows")]
    pub(crate) const fn bits(self) -> u8 {
        self.0
    }
}

/// Explicit reason why an OS window backend is resetting tracked input state.
///
/// Separates keyboard/IME resets from pointer-button cancellation so the X11 `FocusOut`
/// invariant holds everywhere: [`Self::FocusLost`] MUST NEVER cancel held pointer buttons
/// because X11 window managers deliver `FocusOut` mid-click while the implicit pointer grab
/// still delivers `ButtonRelease`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", target_os = "macos", test)),
    allow(dead_code)
)]
pub(crate) enum ResetReason {
    /// Window lost keyboard focus (`FocusOut`, `WM_KILLFOCUS`, `WM_ACTIVATE(0)`,
    /// `wl_keyboard::leave`, `set_keyboard_focus(false)`). NEVER cancels held pointer buttons.
    FocusLost,
    /// Window was unmapped or detached from its host window (`UnmapNotify`,
    /// macOS `viewDidMoveToWindow` with `nil` window).
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    Unmapped,
    /// Pointer device/capability disappeared (`wl_seat` lost `WL_SEAT_CAPABILITY_POINTER`).
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    PointerLost,
    /// Keyboard device/capability disappeared (`wl_seat` lost `WL_SEAT_CAPABILITY_KEYBOARD`).
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    KeyboardLost,
    /// OS cancelled active pointer capture or modal gesture (`WM_CAPTURECHANGED`,
    /// `WM_CANCELMODE`, `WM_POINTERCAPTURECHANGED`, macOS `windowDidResignKey`).
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "macos", test)),
        allow(dead_code)
    )]
    CaptureCancelled,
    /// Window was destroyed (`DestroyNotify`, `WM_DESTROY`, or teardown).
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "windows", test)),
        allow(dead_code)
    )]
    Destroyed,
}

#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", target_os = "macos", test)),
    allow(dead_code)
)]
impl ResetReason {
    /// Returns `true` when this reset cancels held pointer/touch state and emits
    /// [`NativeEvent::PointerCancel`].
    #[must_use]
    pub(crate) const fn cancels_pointer(self) -> bool {
        matches!(
            self,
            Self::Unmapped | Self::PointerLost | Self::CaptureCancelled | Self::Destroyed
        )
    }

    /// Returns `true` when this reset clears tracked keyboard held keys, modifiers, repeat,
    /// and IME composition state.
    #[must_use]
    pub(crate) const fn resets_keyboard(self) -> bool {
        !matches!(self, Self::PointerLost)
    }
}

/// Applies pointer-button cancellation for `reason`, clearing `buttons` and emitting
/// [`NativeEvent::PointerCancel`] only when `reason.cancels_pointer()` and a button or touch
/// was held. Returns `true` if `PointerCancel` was emitted.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", target_os = "macos", test)),
    allow(dead_code)
)]
pub(super) fn apply_pointer_reset(
    reason: ResetReason,
    buttons: &mut NativeButtons,
    touch_active: bool,
    events: &mut NativeInputQueue,
) -> bool {
    if !reason.cancels_pointer() {
        return false;
    }
    let had_held = !buttons.is_empty() || touch_active;
    buttons.clear();
    if had_held {
        events.push(NativeEvent::PointerCancel);
    }
    had_held
}

/// Maps an X11 `ButtonPress`/`ButtonRelease` button number (`1..=3`, `8`, `9`) to [`NativeButton`].
/// Scroll wheel buttons (`4..=7`) and unknown button codes (`0`, `10+`) return `None`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
#[must_use]
pub(super) const fn x11_button(button: u32) -> Option<NativeButton> {
    match button {
        1 => Some(NativeButton::Primary),
        2 => Some(NativeButton::Middle),
        3 => Some(NativeButton::Secondary),
        8 => Some(NativeButton::Back),
        9 => Some(NativeButton::Forward),
        _ => None,
    }
}

/// Maps a Linux evdev / Wayland `wl_pointer::button` code (`BTN_LEFT..=BTN_EXTRA`) to
/// [`NativeButton`]. Unknown button codes are dropped (`None`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
#[must_use]
pub(super) const fn wayland_button(button: u32) -> Option<NativeButton> {
    match button {
        0x110 => Some(NativeButton::Primary),   // BTN_LEFT
        0x111 => Some(NativeButton::Secondary), // BTN_RIGHT
        0x112 => Some(NativeButton::Middle),    // BTN_MIDDLE
        0x113 => Some(NativeButton::Back),      // BTN_SIDE
        0x114 => Some(NativeButton::Forward),   // BTN_EXTRA
        _ => None,
    }
}

/// Maps an AppKit `otherMouseDown:`/`otherMouseUp:` `NSEvent::buttonNumber` to [`NativeButton`].
/// `2` is Middle, `3` is Back, `4` is Forward; all other numbers are dropped (`None`).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[must_use]
pub(super) const fn macos_other_button(button_number: isize) -> Option<NativeButton> {
    match button_number {
        2 => Some(NativeButton::Middle),
        3 => Some(NativeButton::Back),
        4 => Some(NativeButton::Forward),
        _ => None,
    }
}

/// Decodes a Win32 mouse button down/up message into `(NativeButton, pressed)`.
/// Unknown `XBUTTON` identifiers in `HIWORD(wParam)` are dropped (`None`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[must_use]
pub(super) const fn win32_button(msg: u32, wparam: usize) -> Option<(NativeButton, bool)> {
    match msg {
        0x0201 => Some((NativeButton::Primary, true)),
        0x0202 => Some((NativeButton::Primary, false)),
        0x0204 => Some((NativeButton::Secondary, true)),
        0x0205 => Some((NativeButton::Secondary, false)),
        0x0207 => Some((NativeButton::Middle, true)),
        0x0208 => Some((NativeButton::Middle, false)),
        0x020B | 0x020C => {
            let btn = match (wparam >> 16) & 0xFFFF {
                1 => NativeButton::Back,    // XBUTTON1
                2 => NativeButton::Forward, // XBUTTON2
                _ => return None,
            };
            Some((btn, msg == 0x020B))
        }
        _ => None,
    }
}

/// True iff a Win32 window with `has_parent` and `style` is an embedded hosted child (`WS_CHILD`)
/// rather than a standalone window or owned top-level popup.
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) const fn win32_is_embedded_child_flags(has_parent: bool, style: u32) -> bool {
    const WS_CHILD: u32 = 0x4000_0000;
    has_parent && (style & WS_CHILD) != 0
}

/// Builds the Win32 `WM_KEYDOWN`/`WM_KEYUP` `lParam` for a forwarded key, setting extended-key bit
/// 24 (`0x0100_0000`) for navigation keys (`Insert`/`Delete`/`Home`/`End`/`PageUp`/`PageDown`/arrows).
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) const fn win32_forwarded_key_lparam(
    key: NativeKey,
    scancode: u32,
    pressed: bool,
) -> isize {
    let ext: usize = match key {
        NativeKey::Insert
        | NativeKey::Delete
        | NativeKey::Home
        | NativeKey::End
        | NativeKey::PageUp
        | NativeKey::PageDown
        | NativeKey::Left
        | NativeKey::Right
        | NativeKey::Up
        | NativeKey::Down => 0x0100_0000,
        _ => 0,
    };
    let flags: usize = if pressed { 1 } else { 0xC000_0001 };
    (((scancode & 0xFF) as usize) << 16 | ext | flags) as isize
}

/// Translates Win32 clipboard command messages (`WM_CUT = 0x0300`, `WM_COPY = 0x0301`,
/// `WM_PASTE = 0x0302`) into synthetic `Ctrl+X/C/V` press+release [`NativeEvent`] pairs when an
/// editable field holds focus (`wants_text == true`). Returns `None` otherwise so `wnd_proc`
/// falls through to `DefWindowProcW`.
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) fn win32_clipboard_message_events(
    msg: u32,
    wants_text: bool,
    release_mods: NativeMods,
) -> Option<[NativeEvent; 2]> {
    if !wants_text {
        return None;
    }
    let (ch, phys) = match msg {
        0x0300 => ('x', crate::keys::PhysicalKey::KeyX), // WM_CUT
        0x0301 => ('c', crate::keys::PhysicalKey::KeyC), // WM_COPY
        0x0302 => ('v', crate::keys::PhysicalKey::KeyV), // WM_PASTE
        _ => return None,
    };
    let key = NativeKey::Char(ch);
    let ctrl = NativeMods {
        ctrl: true,
        ..NativeMods::default()
    };
    Some([
        NativeEvent::KeyDown {
            key,
            code: Some(phys),
            text: String::new(),
            mods: ctrl,
            repeat: false,
        },
        NativeEvent::KeyUp {
            key,
            code: Some(phys),
            mods: release_mods,
        },
    ])
}

/// Shared backing-scale state across all backends.
///
/// Tracks the latest OS/compositor scale (`os`) independently from an optional explicit DAW
/// `host_override` so OS DPI/fractional-scale updates never clobber an active override (including
/// `Some(1.0)`) and clearing the override restores the true OS scale.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ScaleState {
    os: f64,
    host_override: Option<f64>,
}

#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
impl ScaleState {
    #[must_use]
    pub(super) const fn new(os: f64) -> Self {
        Self {
            os: Self::sanitize(os),
            host_override: None,
        }
    }

    const fn sanitize(scale: f64) -> f64 {
        if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.25, 8.0)
        } else {
            1.0
        }
    }

    #[must_use]
    pub(super) const fn effective(self) -> f64 {
        match self.host_override {
            Some(s) => s,
            None => self.os,
        }
    }

    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) const fn os(self) -> f64 {
        self.os
    }

    #[must_use]
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(super) const fn has_host_override(self) -> bool {
        self.host_override.is_some()
    }

    /// Sets or clears an explicit DAW host override and returns the new effective scale.
    pub(super) fn set_host_override(&mut self, scale: Option<f64>) -> f64 {
        self.host_override = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(0.25, 8.0));
        self.effective()
    }

    /// Applies an explicit `set_scale` update (updates `host_override` when active, otherwise `os`).
    /// Returns the new effective scale if `scale` was finite and `> 0.0`.
    pub(super) fn set_manual_scale(&mut self, scale: f64) -> Option<f64> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let clamped = scale.clamp(0.25, 8.0);
        if self.host_override.is_some() {
            self.host_override = Some(clamped);
        } else {
            self.os = clamped;
        }
        Some(self.effective())
    }

    /// Records a new OS/compositor scale. Always updates `os`, but returns `None` when a
    /// `host_override` is active or when the effective scale changed by `<= eps`.
    pub(super) fn on_os_scale(&mut self, new_os: f64, eps: f64) -> Option<f64> {
        if !new_os.is_finite() || new_os <= 0.0 {
            return None;
        }
        let clamped = new_os.clamp(0.25, 8.0);
        let prev = self.effective();
        self.os = clamped;
        if self.host_override.is_some() {
            return None;
        }
        ((prev - clamped).abs() > eps).then_some(clamped)
    }
}

/// Trackpad / touch scroll gesture or inertial momentum phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ScrollPhase {
    /// No active gesture or momentum phase (e.g. discrete mouse wheel).
    #[default]
    None,
    MayBegin,
    Began,
    Changed,
    Stationary,
    Ended,
    Cancelled,
}

/// Platform scroll metadata accompanying high-precision / trackpad scroll events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ScrollMeta {
    /// Direct finger gesture phase (`NSEvent.phase` on macOS).
    pub phase: ScrollPhase,
    /// Inertial coasting phase after fingers lift (`NSEvent.momentumPhase` on macOS).
    pub momentum_phase: ScrollPhase,
    /// True when the OS inverts scroll direction ("Natural scrolling" on macOS).
    pub direction_inverted: bool,
    /// True for pixel/trackpad deltas (`hasPreciseScrollingDeltas` on macOS).
    pub precise: bool,
}

impl ScrollMeta {
    /// Returns `true` when this scroll event is OS-synthesized inertial momentum coasting
    /// after fingers lifted off the trackpad.
    #[must_use]
    pub const fn is_momentum(self) -> bool {
        !matches!(self.momentum_phase, ScrollPhase::None)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NativeEvent {
    Resize(u32, u32),
    ScaleChanged(f64),
    PointerMove(f32, f32, NativeMods),
    PointerDown(NativeButton, f32, f32, NativeMods),
    PointerUp(NativeButton, f32, f32, NativeMods),
    PointerEnter,
    PointerLeave,
    /// OS cancelled active pointer capture or drag (e.g. `WM_CAPTURECHANGED` / `WM_CANCELMODE` /
    /// `WM_POINTERCAPTURECHANGED`, focus/grab cancel). Must release capture without synthesizing a click.
    PointerCancel,
    Wheel(f32, f32, NativeMods),
    /// Scroll wheel / trackpad event carrying gesture phase, inertial momentum phase, and
    /// natural-scroll inversion metadata.
    Scroll {
        dx: f32,
        dy: f32,
        mods: NativeMods,
        meta: ScrollMeta,
    },
    KeyDown {
        key: NativeKey,
        code: Option<crate::PhysicalKey>,
        text: String,
        mods: NativeMods,
        repeat: bool,
    },
    KeyUp {
        key: NativeKey,
        code: Option<crate::PhysicalKey>,
        mods: NativeMods,
    },
    /// A key the editor's [`crate::KeyClaims`] do not keep; the window already gave it to the host.
    /// `xkb` is `[keycode, keysym, modifier mask]` on Wayland, for the host's XKB key forwarding.
    KeyPassed {
        key: NativeKey,
        mods: NativeMods,
        pressed: bool,
        xkb: Option<[u32; 3]>,
    },
    /// Pure modifier key state changed (Shift, Ctrl, Alt, Meta) without a non-modifier key press.
    ModifiersChanged(NativeMods),
    /// OS Input Method Editor (IME) composition or commit event in causal arrival order.
    Ime(NativeImeEvent),
    /// Inbound OS file-drag event in causal arrival order.
    FileDrop(crate::dnd::InboundDropEvent),
    FocusChanged(bool),
    /// A screen reader moved to the control with this [`crate::AccessNode::id`].
    FocusControl(u64),
    CloseRequested,
    Expose,
    OutboundDrag(crate::dnd::OutboundDragEvent),
    /// Display refresh rate or scale metrics changed on the window's active output (including
    /// same-scale monitor moves such as 60 Hz 100% -> 144 Hz 100% or live display-mode changes).
    DisplayMetricsChanged {
        refresh_hz: f64,
        scale: f64,
    },
}

/// Alias for the unified, causally ordered native input and window event stream.
pub type NativeInputEvent = NativeEvent;

/// Single causally ordered event queue preserving exact arrival order across pointer, focus,
/// keyboard, IME, and drag-and-drop events while coalescing ONLY adjacent compatible
/// `PointerMove` events (identical modifier mask, never reordering across non-motion boundaries).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct NativeInputQueue {
    events: Vec<NativeEvent>,
    /// Pointer buttons currently held across drains so multi-tick drags preserve peak excursion.
    held_buttons: NativeButtons,
    /// Per-button press origin `(x, y)` indexed by [`NativeButton::index`] for bounding coalesced
    /// drag excursion envelopes relative to every currently held button.
    drag_anchors: [Option<(f32, f32)>; NativeButton::COUNT],
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn modifiers_changed(last: &mut NativeMods, next: NativeMods) -> Option<NativeMods> {
    (std::mem::replace(last, next) != next).then_some(next)
}

impl NativeInputQueue {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn pass_key(&mut self, key: NativeKey, mods: NativeMods, pressed: bool, xkb: Option<[u32; 3]>) {
        self.push(NativeEvent::KeyPassed {
            key,
            mods,
            pressed,
            xkb,
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn kept_key(
        &mut self,
        key: NativeKey,
        code: Option<crate::PhysicalKey>,
        text: String,
        mods: NativeMods,
        pressed: bool,
        repeat: bool,
    ) {
        self.push(if pressed {
            NativeEvent::KeyDown {
                key,
                code,
                text,
                mods,
                repeat,
            }
        } else {
            NativeEvent::KeyUp { key, code, mods }
        });
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn ime_delete(&mut self, before: usize, after: usize) {
        for (n, key, code) in [
            (before, NativeKey::Backspace, crate::PhysicalKey::Backspace),
            (after, NativeKey::Delete, crate::PhysicalKey::Delete),
        ] {
            for _ in 0..n {
                for down in [true, false] {
                    self.kept_key(
                        key,
                        Some(code),
                        String::new(),
                        NativeMods::default(),
                        down,
                        false,
                    );
                }
            }
        }
    }

    #[must_use]
    pub const fn new() -> Self {
        Self {
            events: Vec::new(),
            held_buttons: NativeButtons::EMPTY,
            drag_anchors: [None; NativeButton::COUNT],
        }
    }

    /// Pushes `ev` into `out`, coalescing adjacent `PointerMove` events with identical modifiers
    /// and adjacent `DisplayMetricsChanged` notifications.
    pub fn push_coalesced(out: &mut Vec<NativeEvent>, ev: NativeEvent) {
        if let NativeEvent::PointerMove(x, y, mods) = ev
            && let Some(NativeEvent::PointerMove(px, py, pmods)) = out.last_mut()
            && *pmods == mods
        {
            (*px, *py) = (x, y);
            return;
        }
        if let NativeEvent::DisplayMetricsChanged { refresh_hz, scale } = ev
            && let Some(NativeEvent::DisplayMetricsChanged {
                refresh_hz: prev_hz,
                scale: prev_scale,
            }) = out.last_mut()
        {
            (*prev_hz, *prev_scale) = (refresh_hz, scale);
            return;
        }
        out.push(ev);
    }

    /// Pushes a held-button `PointerMove` preserving a bounded excursion envelope relative to
    /// every active press anchor in `anchors` so fast out-and-back drags never collapse into a
    /// click, regardless of button press order.
    ///
    /// For each active held button anchor, retains the farthest point from the trailing compatible
    /// `PointerMove` run (when strictly farther than the newest position `(x, y)`), deduplicated
    /// in chronological order before the latest `(x, y)`. Single-button drags retain at most 2
    /// points `[peak, latest]` (1 point when monotonic); multi-button drags are bounded at
    /// `<= active_buttons + 1 <= 6` points with zero heap allocation.
    fn push_drag_move(
        out: &mut Vec<NativeEvent>,
        anchors: &[Option<(f32, f32)>; NativeButton::COUNT],
        x: f32,
        y: f32,
        mods: NativeMods,
    ) {
        let dist_sq = |px: f32, py: f32, anchor: (f32, f32)| -> f32 {
            let (dx, dy) = (px - anchor.0, py - anchor.1);
            let d2 = dx * dx + dy * dy;
            if d2.is_finite() { d2 } else { 0.0 }
        };

        let mut run_start = out.len();
        while run_start > 0 {
            if let NativeEvent::PointerMove(_, _, m) = out[run_start - 1]
                && m == mods
            {
                run_start -= 1;
            } else {
                break;
            }
        }
        if run_start == out.len() {
            out.push(NativeEvent::PointerMove(x, y, mods));
            return;
        }

        // Collect the best existing run index (if strictly farther than `(x, y)`) for each anchor.
        let mut keep_indices = [None::<usize>; NativeButton::COUNT];
        let mut keep_len = 0usize;
        for anchor in anchors.iter().flatten().copied() {
            let mut best_d = dist_sq(x, y, anchor);
            let mut best_idx = None;
            for (idx, ev) in out[run_start..].iter().enumerate() {
                if let NativeEvent::PointerMove(px, py, _) = *ev {
                    let d = dist_sq(px, py, anchor);
                    if d > best_d {
                        best_d = d;
                        best_idx = Some(run_start + idx);
                    }
                }
            }
            if let Some(bi) = best_idx
                && !keep_indices[..keep_len].contains(&Some(bi))
            {
                keep_indices[keep_len] = Some(bi);
                keep_len += 1;
            }
        }

        // Sort kept indices chronologically (at most 5 elements) and compact in place before `(x, y)`.
        keep_indices[..keep_len].sort_unstable();
        let mut kept_points = [(0.0f32, 0.0f32); NativeButton::COUNT];
        for (dst, idx) in kept_points[..keep_len]
            .iter_mut()
            .zip(keep_indices[..keep_len].iter().flatten().copied())
        {
            if let NativeEvent::PointerMove(px, py, _) = out[idx] {
                *dst = (px, py);
            }
        }
        out.truncate(run_start);
        for &(px, py) in &kept_points[..keep_len] {
            out.push(NativeEvent::PointerMove(px, py, mods));
        }
        out.push(NativeEvent::PointerMove(x, y, mods));
    }

    /// Enqueues a [`NativeEvent`] in causal order, coalescing only adjacent compatible `PointerMove`
    /// while preserving a bounded excursion envelope relative to every currently held button origin.
    pub fn push(&mut self, ev: NativeEvent) {
        match ev {
            NativeEvent::PointerDown(btn, x, y, _) => {
                self.drag_anchors[btn.index()] = Some((x, y));
                self.held_buttons.insert(btn);
                self.events.push(ev);
            }
            NativeEvent::PointerUp(btn, _, _, _) => {
                self.held_buttons.remove(btn);
                self.drag_anchors[btn.index()] = None;
                self.events.push(ev);
            }
            NativeEvent::PointerCancel => {
                self.held_buttons.clear();
                self.drag_anchors = [None; NativeButton::COUNT];
                self.events.push(ev);
            }
            NativeEvent::PointerMove(x, y, mods) if !self.held_buttons.is_empty() => {
                Self::push_drag_move(&mut self.events, &self.drag_anchors, x, y, mods);
            }
            other => Self::push_coalesced(&mut self.events, other),
        }
    }

    /// Enqueues an IME event in causal arrival order.
    pub fn push_ime(&mut self, ev: NativeImeEvent) {
        self.events.push(NativeEvent::Ime(ev));
    }

    /// Enqueues an inbound OS file-drop event in causal arrival order.
    pub fn push_file_drop(&mut self, ev: crate::dnd::InboundDropEvent) {
        self.events.push(NativeEvent::FileDrop(ev));
    }

    pub fn extend<I: IntoIterator<Item = NativeEvent>>(&mut self, iter: I) {
        for ev in iter {
            self.push(ev);
        }
    }

    /// Drains all queued events into `out`, preserving causal order and drag excursion envelopes.
    pub fn drain_into(&mut self, out: &mut Vec<NativeEvent>) {
        out.append(&mut self.events);
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.held_buttons.clear();
        self.drag_anchors = [None; NativeButton::COUNT];
    }

    pub fn last_mut(&mut self) -> Option<&mut NativeEvent> {
        self.events.last_mut()
    }

    pub fn retain<F: FnMut(&NativeEvent) -> bool>(&mut self, f: F) {
        self.events.retain(f);
    }

    #[must_use]
    pub fn as_slice(&self) -> &[NativeEvent] {
        &self.events
    }

    /// Returns `true` if any queued event is direct user or window-lifecycle input that should
    /// preempt animation/expose overload cooldowns or host-input yielding.
    #[must_use]
    pub fn has_user_input(&self) -> bool {
        self.events.iter().any(|ev| match ev {
            NativeEvent::PointerDown(..)
            | NativeEvent::PointerUp(..)
            | NativeEvent::PointerCancel
            | NativeEvent::Wheel(..)
            | NativeEvent::Scroll { .. }
            | NativeEvent::KeyDown { .. }
            | NativeEvent::KeyUp { .. }
            | NativeEvent::ModifiersChanged(_)
            | NativeEvent::Ime(_)
            | NativeEvent::FileDrop(_)
            | NativeEvent::FocusChanged(_)
            | NativeEvent::FocusControl(_)
            | NativeEvent::CloseRequested
            | NativeEvent::Resize(..)
            | NativeEvent::ScaleChanged(_) => true,
            NativeEvent::PointerMove(..)
            | NativeEvent::PointerEnter
            | NativeEvent::PointerLeave
            | NativeEvent::KeyPassed { .. }
            | NativeEvent::Expose
            | NativeEvent::OutboundDrag(_)
            | NativeEvent::DisplayMetricsChanged { .. } => false,
        })
    }
}

#[derive(Clone, Debug)]
enum WakeInner {
    Headless(Arc<AtomicBool>),
    #[cfg(target_os = "linux")]
    EventFd(Arc<linux_sys::WakeFd>),
    #[cfg(target_os = "windows")]
    Win32(Arc<win32::Win32Wake>),
    #[cfg(target_os = "macos")]
    AppKit(Arc<macos::MacWake>),
}

#[derive(Clone, Debug)]
pub struct WakeHandle(WakeInner);
impl WakeHandle {
    pub fn wake(&self) {
        match &self.0 {
            WakeInner::Headless(flag) => flag.store(true, Ordering::Release),
            #[cfg(target_os = "linux")]
            WakeInner::EventFd(fd) => fd.wake(),
            #[cfg(target_os = "windows")]
            WakeInner::Win32(ev) => ev.wake(),
            #[cfg(target_os = "macos")]
            WakeInner::AppKit(rl) => rl.wake(),
        }
    }
}

/// None is a parked pump. A nested invocation leaves the existing deadline alone.
#[derive(Clone, Copy)]
struct PumpDeadline(Option<std::time::Duration>);
impl PumpDeadline {
    fn after_work(self, outcome: EmbeddedWakeOutcome) -> Self {
        use EmbeddedWakeOutcome::*;
        match outcome {
            Idle => Self(None),
            Active => Self(Some(std::time::Duration::from_millis(16))),
            ActiveAfter(delay) => Self(Some(delay)),
            Reentrant => self,
        }
    }

    #[cfg(target_os = "linux")]
    fn wait_ms(caller: Option<u32>, work: Option<u32>) -> Option<u32> {
        caller.into_iter().chain(work).min()
    }
}

#[cfg(target_os = "linux")]
fn ceil_ms(d: std::time::Duration) -> u32 {
    d.as_nanos()
        .div_ceil(1_000_000)
        .min(u128::from(i32::MAX as u32)) as u32
}

/// Which event source woke [`NativeWindow::wait_many_timeout_detailed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitWake {
    /// The wait timed out with no ready event source.
    Timeout,
    /// Only the primary window event source or wake handle became ready.
    Primary,
    /// One or more extra (child/popup) event sources became ready (possibly alongside primary).
    Extra,
}

impl WaitWake {
    /// Returns `true` when any event source became ready before timeout.
    #[must_use]
    pub const fn woke(self) -> bool {
        !matches!(self, Self::Timeout)
    }

    /// Returns `true` when an extra (child/popup) event source became ready.
    #[must_use]
    pub const fn extra_ready(self) -> bool {
        matches!(self, Self::Extra)
    }
}

/// Result returned by an embedded child-window wake callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedWakeOutcome {
    /// All windows settled to idle; disarm any active animation timer (0 Hz sleep).
    Idle,
    /// At least one window wants another frame soon; keep a lightweight frame timer armed.
    Active,
    /// At least one window wants another frame after a specific delay (e.g. occlusion backoff).
    ActiveAfter(std::time::Duration),
    /// Re-entrant invocation while an outer pump is already running; leave timer state unchanged.
    Reentrant,
}

#[derive(Clone)]
pub(super) struct EmbeddedWakeCallback(Arc<dyn Fn() -> EmbeddedWakeOutcome + Send + Sync>);

impl EmbeddedWakeCallback {
    pub(super) fn new(f: Arc<dyn Fn() -> EmbeddedWakeOutcome + Send + Sync>) -> Self {
        Self(f)
    }

    pub(super) fn invoke(&self) -> EmbeddedWakeOutcome {
        (self.0)()
    }
}

impl fmt::Debug for EmbeddedWakeCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmbeddedWakeCallback(..)")
    }
}

#[cfg(any(target_os = "windows", test))]
pub(super) const WIN32_EMBEDDED_PUMP_DEFAULT_MS: u32 = 16;

/// Fair per-tick UI-thread slice budget (`8 ms`) for Win32 embedded wakes.
#[cfg(any(target_os = "windows", test))]
pub(super) const WIN32_WAKE_BUDGET_MS: u64 = 8;

/// Upper bound (`50 ms`) on Win32 embedded wake overload cooldown so heavy/software-GPU frames
/// always leave breathing room for host `WM_TIMER`, `WM_PAINT`, and transport input.
#[cfg(any(target_os = "windows", test))]
pub(super) const WIN32_MAX_COOLDOWN_MS: u64 = 50;

/// Maximum consecutive host-input yields (`QS_KEY | QS_MOUSEBUTTON`) before running one wake
/// tick so flooded host input can never permanently starve the plugin UI.
#[cfg(any(target_os = "windows", test))]
pub(super) const WIN32_MAX_INPUT_YIELDS: u8 = 2;

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Win32TimerAction {
    Arm(u32),
    Disarm,
    NoChange,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Win32WakeDecision {
    Invoke,
    Defer(u32),
}

/// Host UI-thread fairness & overload-cooldown gate shared by Win32 `WM_MORF_WAKE` and
/// `WM_TIMER(EMBEDDED_PUMP_TIMER_ID)` callbacks.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Win32WakeFairness {
    overload_until: Option<std::time::Instant>,
    consecutive_input_yields: u8,
}

#[cfg(any(target_os = "windows", test))]
impl Win32WakeFairness {
    #[must_use]
    pub(super) fn cooldown_remaining_ms(&self, now: std::time::Instant) -> Option<u32> {
        let until = self.overload_until?;
        let rem = until.checked_duration_since(now)?;
        if rem.is_zero() {
            return None;
        }
        Some(win32_wake_delay_ms(rem).max(WIN32_EMBEDDED_PUMP_DEFAULT_MS))
    }

    pub(super) fn decide_before_invoke(
        &mut self,
        now: std::time::Instant,
        has_local_user_input: bool,
        host_input_queued: bool,
    ) -> Win32WakeDecision {
        if !has_local_user_input {
            if let Some(delay_ms) = self.cooldown_remaining_ms(now) {
                return Win32WakeDecision::Defer(delay_ms);
            }
            self.overload_until = None;
            if host_input_queued && self.consecutive_input_yields < WIN32_MAX_INPUT_YIELDS {
                self.consecutive_input_yields = self.consecutive_input_yields.saturating_add(1);
                return Win32WakeDecision::Defer(WIN32_EMBEDDED_PUMP_DEFAULT_MS);
            }
        }
        self.consecutive_input_yields = 0;
        Win32WakeDecision::Invoke
    }

    pub(super) fn record_invoke_duration(
        &mut self,
        now: std::time::Instant,
        elapsed: std::time::Duration,
    ) {
        if elapsed > std::time::Duration::from_millis(WIN32_WAKE_BUDGET_MS) {
            let cooldown = elapsed
                .saturating_mul(2)
                .min(std::time::Duration::from_millis(WIN32_MAX_COOLDOWN_MS));
            self.overload_until = Some(now + cooldown);
        } else if self.overload_until.is_some_and(|until| until <= now) {
            self.overload_until = None;
        }
    }

    #[must_use]
    pub(super) fn next_timer_action(
        &self,
        armed_ms: Option<u32>,
        outcome: EmbeddedWakeOutcome,
        now: std::time::Instant,
    ) -> Win32TimerAction {
        let delay = PumpDeadline(armed_ms.map(|ms| std::time::Duration::from_millis(ms.into())))
            .after_work(outcome);
        if matches!(outcome, EmbeddedWakeOutcome::Reentrant) {
            return Win32TimerAction::NoChange;
        }
        let target = delay
            .0
            .map(|dur| win32_wake_delay_ms(dur).max(self.cooldown_remaining_ms(now).unwrap_or(0)));
        if target == armed_ms {
            Win32TimerAction::NoChange
        } else {
            target.map_or(Win32TimerAction::Disarm, Win32TimerAction::Arm)
        }
    }
}

/// Tracks live Win32 embedded-wake target HWNDs shared between an embedded root window and any
/// owned top-level popup windows sharing the same `Win32Wake`.
///
/// The primary embedded root HWND takes precedence while attached; secondary (popup) HWNDs never
/// clobber it, and closing or detaching a popup only removes its own handle so parent wakeups
/// stay intact.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
pub(super) struct Win32WakeTargets {
    primary: Option<usize>,
    secondaries: Vec<usize>,
}

#[cfg(any(target_os = "windows", test))]
impl Win32WakeTargets {
    /// Registers `hwnd` (ignoring `0`) and returns the effective active HWND (`0` if none).
    pub(super) fn register(&mut self, hwnd: usize, is_primary: bool) -> usize {
        if hwnd == 0 {
            return self.active();
        }
        if is_primary {
            self.secondaries.retain(|&h| h != hwnd);
            self.primary = Some(hwnd);
        } else if self.primary != Some(hwnd) && !self.secondaries.contains(&hwnd) {
            self.secondaries.push(hwnd);
        }
        self.active()
    }

    /// Unregisters `hwnd` (no-op if `0` or not registered) and returns the effective active HWND.
    pub(super) fn unregister(&mut self, hwnd: usize) -> usize {
        if hwnd != 0 {
            if self.primary == Some(hwnd) {
                self.primary = None;
            }
            self.secondaries.retain(|&h| h != hwnd);
        }
        self.active()
    }

    /// Returns the currently active wake target HWND (`0` if none).
    #[must_use]
    pub(super) fn active(&self) -> usize {
        self.primary
            .or_else(|| self.secondaries.last().copied())
            .unwrap_or(0)
    }
}

/// Decorated physical bounds resolved for a Win32 top-level popup window.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Win32PopupBounds {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) client_w: u32,
    pub(super) client_h: u32,
    pub(super) outer_w: u32,
    pub(super) outer_h: u32,
}

/// Resolves Win32 popup physical position, client size, and full decorated outer size so the
/// complete window — including its DPI-scaled non-client caption and frame `chrome_phys` — stays
/// inside `work_phys` (`rcWork`).
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) fn resolve_win32_popup_bounds(
    req_size_logical: (u32, u32),
    min_size_logical: (u32, u32),
    placement: crate::Placement,
    scale: f64,
    editor_phys: (i32, i32, u32, u32),
    work_phys: (i32, i32, u32, u32),
    chrome_phys: (u32, u32),
) -> Win32PopupBounds {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.max(1.0)
    } else {
        1.0
    };
    let req_phys = crate::floating::physical_size(req_size_logical, s);
    let min_phys = crate::floating::physical_size(min_size_logical, s);
    let max_client_phys = (
        work_phys.2.saturating_sub(chrome_phys.0).max(1),
        work_phys.3.saturating_sub(chrome_phys.1).max(1),
    );
    let (client_w, client_h) =
        crate::clamp_size_to_bounds(req_phys, min_phys, None, Some(max_client_phys));
    let outer_w = client_w.saturating_add(chrome_phys.0);
    let outer_h = client_h.saturating_add(chrome_phys.1);
    let phys_placement = match placement {
        crate::Placement::NearEditor { dx, dy } => crate::Placement::NearEditor {
            dx: (f64::from(dx) * s).round() as i32,
            dy: (f64::from(dy) * s).round() as i32,
        },
        crate::Placement::Centered => crate::Placement::Centered,
        crate::Placement::At { x, y } => crate::Placement::At {
            x: (f64::from(x) * s).round() as i32,
            y: (f64::from(y) * s).round() as i32,
        },
    };
    let (x, y) =
        crate::resolve_placement(phys_placement, (outer_w, outer_h), editor_phys, work_phys);
    Win32PopupBounds {
        x,
        y,
        client_w,
        client_h,
        outer_w,
        outer_h,
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
struct PumpWakerInner<W> {
    generation: u64,
    waker: Option<W>,
}

/// Replaceable, generation-guarded waker slot used by `MacWake` so closing and reopening an
/// embedded `MainThreadPump` cleanly retargets external wakes without blocking audio threads.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
pub(super) struct PumpWakerSlot<W> {
    inner: std::sync::Mutex<PumpWakerInner<W>>,
    pending_wake: AtomicBool,
}

#[cfg(any(target_os = "macos", test))]
impl<W> PumpWakerSlot<W> {
    pub(super) const fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(PumpWakerInner {
                generation: 0,
                waker: None,
            }),
            pending_wake: AtomicBool::new(false),
        }
    }

    /// Drains any latched `pending_wake` onto the currently installed waker without blocking.
    /// Re-checks `pending_wake` after releasing the mutex so a concurrent waker that failed
    /// `try_lock()` while we held the lock can never lose its wake.
    fn drain_pending_nonblocking(&self, mut wake_fn: impl FnMut(&W)) {
        while self.pending_wake.load(Ordering::SeqCst) {
            let Ok(guard) = self.inner.try_lock() else {
                // Another thread currently holds the lock and will re-check `pending_wake`
                // immediately after dropping its guard.
                return;
            };
            let Some(waker) = guard.waker.as_ref() else {
                // Detached: keep `pending_wake = true` so the next `set()` replays it.
                return;
            };
            if !self.pending_wake.swap(false, Ordering::SeqCst) {
                continue;
            }
            wake_fn(waker);
            drop(guard);
        }
    }

    /// Replaces the active waker, returning its unique generation token. If a concurrent
    /// non-blocking [`Self::wake_with`] contended with the swap, replays the wake on the newly
    /// installed waker after releasing the lock.
    pub(super) fn set(&self, waker: W, wake_fn: impl FnMut(&W)) -> u64 {
        let token = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.wrapping_add(1).max(1);
            guard.waker = Some(waker);
            guard.generation
        };
        self.drain_pending_nonblocking(wake_fn);
        token
    }

    /// Clears the slot only if its current generation matches `token` (prevents a stale pump
    /// teardown from clobbering a newer pump). Replays any concurrent `pending_wake` if a newer
    /// waker remains installed.
    pub(super) fn clear_if_token(&self, token: u64, wake_fn: impl FnMut(&W)) -> bool {
        let cleared = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation == token {
                guard.waker = None;
                true
            } else {
                false
            }
        };
        if !cleared {
            self.drain_pending_nonblocking(wake_fn);
        }
        cleared
    }

    /// Unconditionally clears any stored waker (used on final window detach/drop).
    pub(super) fn clear_all(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.waker = None;
        self.pending_wake.store(false, Ordering::SeqCst);
    }

    /// Invokes `wake_fn` on the active waker without ever blocking the caller (e.g. an audio
    /// thread). If a concurrent caller holds the lock, `pending_wake` stays latched and is
    /// replayed immediately after that holder releases the lock.
    pub(super) fn wake_with(&self, wake_fn: impl FnMut(&W)) {
        self.pending_wake.store(true, Ordering::SeqCst);
        self.drain_pending_nonblocking(wake_fn);
    }
}

/// Resolves the post-invoke [`EmbeddedWakeOutcome`] after unlatching `wake_posted`, ensuring a
/// wake or window event that arrived while `cb.invoke()` was running is never lost when the
/// callback returned `Idle`.
///
/// Returns `(resolved_outcome, should_post_immediate_wake)`.
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) const fn win32_resolve_wake_outcome(
    outcome: EmbeddedWakeOutcome,
    wake_missed: bool,
    events_pending: bool,
    has_user_input: bool,
) -> (EmbeddedWakeOutcome, bool) {
    if matches!(outcome, EmbeddedWakeOutcome::Idle) && (wake_missed || events_pending) {
        if has_user_input {
            (EmbeddedWakeOutcome::Idle, true)
        } else {
            (EmbeddedWakeOutcome::Active, false)
        }
    } else {
        (outcome, false)
    }
}

#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_wake_delay_ms(delay: std::time::Duration) -> u32 {
    let ms = delay.as_nanos().saturating_add(999_999) / 1_000_000;
    if ms < 1 {
        1
    } else if ms > 60_000 {
        60_000
    } else {
        ms as u32
    }
}

/// Computes the Win32 `WM_ENTERSIZEMOVE` modal repaint timer interval in milliseconds from the
/// monitor's reported refresh rate (clamped to 4..=16 ms, defaulting to 16 ms when invalid).
#[cfg(any(target_os = "windows", test))]
#[must_use]
pub(super) fn win32_modal_sizemove_interval_ms(refresh_hz: f64) -> u32 {
    if refresh_hz.is_finite() && refresh_hz > 0.0 {
        (1000.0 / refresh_hz).round().clamp(4.0, 16.0) as u32
    } else {
        16
    }
}

#[cfg(test)]
fn win32_next_wake_timer_action(
    armed_ms: Option<u32>,
    outcome: EmbeddedWakeOutcome,
) -> Win32TimerAction {
    Win32WakeFairness::default().next_timer_action(armed_ms, outcome, std::time::Instant::now())
}

/// Stable Linux `epoll` multiplexer combining an embedded editor's primary `event_fd` with
/// dynamically opened/closed child/popup window fds under one host-polled `RawFd`.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct EventFdMux {
    epoll: rustix::fd::OwnedFd,
    primary_fd: Option<i32>,
    children: Vec<(u64, i32)>,
    timer_fd: Option<rustix::fd::OwnedFd>,
    timer_armed: bool,
}

#[cfg(target_os = "linux")]
impl EventFdMux {
    // Child fds are supplied as integers and may already be closed. Pass them to the
    // kernel directly: constructing a BorrowedFd would require a live descriptor.
    fn watch(ep: &rustix::fd::OwnedFd, fd: i32, id: Option<u64>) -> bool {
        use rustix::{event::epoll, fd::AsRawFd};
        unsafe extern "C" {
            fn epoll_ctl(ep: i32, op: i32, fd: i32, event: *mut std::ffi::c_void) -> i32;
        }
        let mut event = epoll::Event {
            flags: epoll::EventFlags::IN,
            data: epoll::EventData::new_u64(id.unwrap_or_default()),
        };
        // EPOLL_CTL_ADD / EPOLL_CTL_DEL. rustix::Event has the native epoll_event layout.
        unsafe {
            epoll_ctl(
                ep.as_raw_fd(),
                if id.is_some() { 1 } else { 2 },
                fd,
                (&raw mut event).cast(),
            ) == 0
        }
    }

    /// Creates a `CLOEXEC` epoll multiplexer watching `primary_fd` (when valid) plus an internal
    /// one-shot monotonic `timerfd` armed only when an embedded editor owes a paced frame.
    #[must_use]
    pub fn new(primary_fd: Option<i32>) -> Option<Self> {
        use rustix::event::epoll;
        use rustix::fd::{FromRawFd as _, OwnedFd};

        let ep = epoll::create(epoll::CreateFlags::CLOEXEC).ok()?;
        let primary = primary_fd.filter(|&fd| fd >= 0);
        if primary.is_some_and(|fd| !Self::watch(&ep, fd, Some(0))) {
            return None;
        }
        let timer_raw = linux_sys::create_wake_timerfd();
        let timer_fd = if timer_raw >= 0 {
            // SAFETY: `timer_raw` is a freshly created `CLOEXEC | NONBLOCK` timerfd owned by `Self`.
            let owned = unsafe { OwnedFd::from_raw_fd(timer_raw) };
            if epoll::add(
                &ep,
                &owned,
                epoll::EventData::new_u64(u64::MAX),
                epoll::EventFlags::IN,
            )
            .is_ok()
            {
                Some(owned)
            } else {
                None
            }
        } else {
            None
        };
        Some(Self {
            epoll: ep,
            primary_fd: primary,
            children: Vec::new(),
            timer_fd,
            timer_armed: false,
        })
    }

    /// Drains any expired one-shot wake timer ticks so level-triggered epoll readiness clears.
    pub fn drain_timer(&mut self) {
        use rustix::fd::AsRawFd as _;
        if let Some(tfd) = &self.timer_fd
            && linux_sys::drain_timerfd(tfd.as_raw_fd()) > 0
        {
            self.timer_armed = false;
        }
    }

    /// Arms (`Some(delay)`) or disarms (`None`, 0 Hz idle) the multiplexed one-shot wake timer.
    pub fn set_wake_after(&mut self, delay: Option<std::time::Duration>) {
        use rustix::fd::AsRawFd as _;
        let Some(tfd) = &self.timer_fd else {
            self.timer_armed = false;
            return;
        };
        let raw = tfd.as_raw_fd();
        match delay {
            Some(d) => {
                let d = d.max(std::time::Duration::from_millis(1));
                if linux_sys::arm_timerfd_oneshot(raw, d) {
                    self.timer_armed = true;
                }
            }
            None => {
                if self.timer_armed {
                    linux_sys::disarm_timerfd(raw);
                    let _ = linux_sys::drain_timerfd(raw);
                    self.timer_armed = false;
                }
            }
        }
    }

    /// Whether the multiplexed one-shot wake timer is currently armed.
    #[must_use]
    pub const fn is_timer_armed(&self) -> bool {
        self.timer_armed
    }

    /// Stable raw epoll fd handed once to the DAW host (`Editor::event_fd`).
    #[must_use]
    pub fn raw_fd(&self) -> i32 {
        use rustix::fd::AsRawFd as _;
        self.epoll.as_raw_fd()
    }

    /// Reconciles the set of watched child `(window_id, event_fd)` pairs with the live child set.
    ///
    /// Handles closed-and-reused fd numbers safely by keying on `(window_id, fd)`.
    pub fn sync_children(&mut self, next: &[(u64, i32)]) {
        let ep = &self.epoll;
        self.children.retain(|pair| {
            if next.contains(pair) {
                return true;
            }
            Self::watch(ep, pair.1, None);
            false
        });
        for &(id, fd) in next {
            if fd >= 0
                && Some(fd) != self.primary_fd
                && !self.children.contains(&(id, fd))
                && Self::watch(ep, fd, Some(id))
            {
                self.children.push((id, fd));
            }
        }
    }

    /// Number of currently registered child window fd entries.
    #[must_use]
    pub fn child_count(&self) -> usize {
        self.children.len()
    }

    /// Non-blocking readiness check on the multiplexed epoll fd (`timeout = 0`).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        use rustix::event::{Timespec, epoll};
        let mut buf = [std::mem::MaybeUninit::<epoll::Event>::uninit(); 4];
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        epoll::wait(&self.epoll, &mut buf, Some(&zero)).is_ok_and(|(events, _)| !events.is_empty())
    }
}

/// CoreGraphics `kCGImageAlphaPremultipliedLast` (`1`, NOT `3` which is straight `kCGImageAlphaLast`).
#[cfg(any(target_os = "macos", test))]
pub(super) const CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;

/// Alpha encoding of an 8-bit sRGB CPU pixel buffer passed to [`NativeWindow::present_rgba8_with_alpha`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CpuAlphaMode {
    /// Straight (unassociated) alpha: RGB channels are not multiplied by alpha (matches MORF `Pixmap`).
    #[default]
    Straight,
    /// Premultiplied (associated) alpha: RGB channels are already multiplied by alpha.
    Premultiplied,
}

/// Whether an OS presentation surface consumes per-pixel premultiplied alpha (`AlphaAware`, e.g.
/// Wayland `WL_SHM_FORMAT_ARGB8888`, X11 depth-32 ARGB visual, macOS `kCGImageAlphaPremultipliedLast`)
/// or ignores the alpha channel (`Opaque`, e.g. Win32 `StretchDIBits` `SRCCOPY`, X11 depth-24 visual).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CpuSurfaceAlpha {
    /// Destination ignores alpha: preserve straight RGB channels without black-matting.
    Opaque,
    /// Destination composites premultiplied alpha: premultiply straight RGB channels once.
    AlphaAware,
}

/// Premultiplies one straight 8-bit color channel by 8-bit alpha with exact rounding and an
/// identity fast path for opaque (`a == 255`) and transparent (`a == 0`) pixels.
#[inline]
#[must_use]
pub const fn premul_channel_u8(c: u8, a: u8) -> u8 {
    match a {
        255 => c,
        0 => 0,
        _ => ((c as u16 * a as u16 + 127) / 255) as u8,
    }
}

/// Converts an `RGBA8` sRGB buffer with the given [`CpuAlphaMode`] into premultiplied `RGBA8`
/// (preserving opaque `a == 255` pixels identically).
#[must_use]
pub fn rgba8_to_premul_rgba8(rgba: &[u8], alpha: CpuAlphaMode) -> Vec<u8> {
    if alpha == CpuAlphaMode::Premultiplied {
        return rgba.to_vec();
    }
    let mut out = vec![0u8; rgba.len()];
    for (s, d) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = s[3];
        if a == 255 {
            d.copy_from_slice(s);
        } else if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            d.copy_from_slice(&[
                premul_channel_u8(s[0], a),
                premul_channel_u8(s[1], a),
                premul_channel_u8(s[2], a),
                a,
            ]);
        }
    }
    out
}

/// Converts an `RGBA8` sRGB buffer with the given [`CpuAlphaMode`] into `BGRA8` matching the
/// destination surface's [`CpuSurfaceAlpha`] contract inside `dst`.
///
/// - `CpuSurfaceAlpha::AlphaAware` + `CpuAlphaMode::Straight`: premultiplies RGB by alpha once
///   (with an identity fast path for `a == 255`).
/// - `CpuSurfaceAlpha::Opaque` or `CpuAlphaMode::Premultiplied`: preserves RGB channels directly
///   without darkening straight pixels against black or double-premultiplying.
pub fn rgba8_to_bgra8_for_surface_slice(
    rgba: &[u8],
    alpha: CpuAlphaMode,
    surface: CpuSurfaceAlpha,
    dst: &mut [u8],
) {
    if surface == CpuSurfaceAlpha::Opaque || alpha == CpuAlphaMode::Premultiplied {
        for (s, d) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
        }
        return;
    }
    for (s, d) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = s[3];
        if a == 255 {
            d.copy_from_slice(&[s[2], s[1], s[0], 255]);
        } else if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            d.copy_from_slice(&[
                premul_channel_u8(s[2], a),
                premul_channel_u8(s[1], a),
                premul_channel_u8(s[0], a),
                a,
            ]);
        }
    }
}

/// Converts an `RGBA8` sRGB buffer into `BGRA8` matching `surface`, resizing `out` to `rgba.len()`.
pub fn rgba8_to_bgra8_for_surface(
    rgba: &[u8],
    alpha: CpuAlphaMode,
    surface: CpuSurfaceAlpha,
    out: &mut Vec<u8>,
) {
    out.resize(rgba.len(), 0);
    rgba8_to_bgra8_for_surface_slice(rgba, alpha, surface, out);
}

/// Converts an `RGBA8` sRGB buffer with the given [`CpuAlphaMode`] into premultiplied `BGRA8`
/// inside `dst` (preserving opaque `a == 255` pixels identically).
pub fn rgba8_to_premul_bgra8_slice(rgba: &[u8], alpha: CpuAlphaMode, dst: &mut [u8]) {
    rgba8_to_bgra8_for_surface_slice(rgba, alpha, CpuSurfaceAlpha::AlphaAware, dst);
}

/// Converts an `RGBA8` sRGB buffer with the given [`CpuAlphaMode`] into premultiplied `BGRA8`,
/// resizing `out` to match `rgba.len()`.
pub fn rgba8_to_premul_bgra8(rgba: &[u8], alpha: CpuAlphaMode, out: &mut Vec<u8>) {
    rgba8_to_bgra8_for_surface(rgba, alpha, CpuSurfaceAlpha::AlphaAware, out);
}

/// Maximum number of sub-rectangles carried through a partial CPU presentation before falling
/// back cleanly to a single full-frame upload/blit.
pub(super) const CPU_DAMAGE_MAX_RECTS: usize = 16;

/// Normalized partial-update plan for a CPU presentation frame (`[x, y, width, height]` in px).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CpuDamagePlan {
    /// Non-empty damage input whose rects all clipped to zero area; no pixels need updating.
    Empty,
    /// Full-frame `[0, 0, width, height]` upload/blit.
    Full,
    /// Non-empty bounded list of clipped, non-zero sub-rectangles covering `<= 75%` of the frame.
    Rects(Vec<[u32; 4]>),
}

impl CpuDamagePlan {
    #[allow(dead_code)]
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[allow(dead_code)]
    #[inline]
    pub(super) fn pixel_count(&self, w: u32, h: u32) -> usize {
        match self {
            Self::Empty => 0,
            Self::Full => (w as usize).saturating_mul(h as usize),
            Self::Rects(rects) => rects
                .iter()
                .map(|r| (r[2] as usize).saturating_mul(r[3] as usize))
                .sum(),
        }
    }
}

/// Clips `[x, y, rw, rh]` to `(0..w, 0..h)`, returning `None` when the intersection has zero area.
#[inline]
fn clip_damage_rect(r: [u32; 4], w: u32, h: u32) -> Option<[u32; 4]> {
    let x0 = r[0].min(w);
    let y0 = r[1].min(h);
    let x1 = r[0].saturating_add(r[2]).min(w);
    let y1 = r[1].saturating_add(r[3]).min(h);
    let rw = x1.saturating_sub(x0);
    let rh = y1.saturating_sub(y0);
    (rw > 0 && rh > 0).then_some([x0, y0, rw, rh])
}

#[inline]
fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    let ox1 = outer[0].saturating_add(outer[2]);
    let oy1 = outer[1].saturating_add(outer[3]);
    let ix1 = inner[0].saturating_add(inner[2]);
    let iy1 = inner[1].saturating_add(inner[3]);
    inner[0] >= outer[0] && inner[1] >= outer[1] && ix1 <= ox1 && iy1 <= oy1
}

#[inline]
fn rect_overlap_or_edge_merge(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let ax1 = a[0].saturating_add(a[2]);
    let ay1 = a[1].saturating_add(a[3]);
    let bx1 = b[0].saturating_add(b[2]);
    let by1 = b[1].saturating_add(b[3]);
    let same_x = a[0] == b[0] && ax1 == bx1;
    let same_y = a[1] == b[1] && ay1 == by1;
    let overlaps = a[0] < bx1 && b[0] < ax1 && a[1] < by1 && b[1] < ay1;
    let touches_y = same_x && (ay1 == b[1] || by1 == a[1]);
    let touches_x = same_y && (ax1 == b[0] || bx1 == a[0]);
    if overlaps || touches_x || touches_y {
        let x0 = a[0].min(b[0]);
        let y0 = a[1].min(b[1]);
        let x1 = ax1.max(bx1);
        let y1 = ay1.max(by1);
        Some([x0, y0, x1 - x0, y1 - y0])
    } else {
        None
    }
}

/// Inserts `rect` into `acc`, coalescing contained/overlapping/edge-sharing rects in place.
fn push_coalesced_damage_rect(acc: &mut Vec<[u32; 4]>, mut rect: [u32; 4]) {
    loop {
        if acc.iter().any(|&existing| rect_contains(existing, rect)) {
            return;
        }
        acc.retain(|&existing| !rect_contains(rect, existing));
        if let Some(pos) = acc
            .iter()
            .position(|&existing| rect_overlap_or_edge_merge(existing, rect).is_some())
        {
            let existing = acc.swap_remove(pos);
            if let Some(merged) = rect_overlap_or_edge_merge(existing, rect) {
                rect = merged;
                continue;
            }
        }
        acc.push(rect);
        return;
    }
}

fn finalize_damage_rects(w: u32, h: u32, rects: Vec<[u32; 4]>) -> CpuDamagePlan {
    if rects.is_empty() {
        return CpuDamagePlan::Empty;
    }
    if rects.len() > CPU_DAMAGE_MAX_RECTS {
        return CpuDamagePlan::Full;
    }
    let total_area = u64::from(w).saturating_mul(u64::from(h));
    if total_area == 0 {
        return CpuDamagePlan::Empty;
    }
    let mut damaged_area = 0u64;
    for r in &rects {
        if r[0] == 0 && r[1] == 0 && r[2] == w && r[3] == h {
            return CpuDamagePlan::Full;
        }
        damaged_area = damaged_area.saturating_add(u64::from(r[2]).saturating_mul(u64::from(r[3])));
    }
    // Fall back to a single full-frame copy/blit when damaged area exceeds 75% of the surface.
    if damaged_area.saturating_mul(4) > total_area.saturating_mul(3) {
        return CpuDamagePlan::Full;
    }
    CpuDamagePlan::Rects(rects)
}

/// Normalizes an optional slice of `[x, y, rw, rh]` pixel damage rectangles for a `w x h` surface:
/// - `None` or `Some(&[])` yields [`CpuDamagePlan::Full`] (safe full-frame upload).
/// - Every rect is clamped to `(w, h)`; zero-area rects are dropped.
/// - Overlapping/contained/shared-edge rects are coalesced.
/// - Exceeding [`CPU_DAMAGE_MAX_RECTS`] or `75%` surface area falls back to [`CpuDamagePlan::Full`].
pub(super) fn normalize_cpu_damage(w: u32, h: u32, damage: Option<&[[u32; 4]]>) -> CpuDamagePlan {
    if w == 0 || h == 0 {
        return CpuDamagePlan::Empty;
    }
    let Some(raw) = damage else {
        return CpuDamagePlan::Full;
    };
    if raw.is_empty() {
        return CpuDamagePlan::Full;
    }
    let mut acc = Vec::with_capacity(raw.len().min(CPU_DAMAGE_MAX_RECTS + 1));
    for &r in raw {
        if let Some(clipped) = clip_damage_rect(r, w, h) {
            push_coalesced_damage_rect(&mut acc, clipped);
            if acc.len() > CPU_DAMAGE_MAX_RECTS {
                return CpuDamagePlan::Full;
            }
        }
    }
    finalize_damage_rects(w, h, acc)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum SlotPendingDamage {
    #[default]
    Clean,
    Rects(Vec<[u32; 4]>),
    Full,
}

#[derive(Debug, Clone, Default)]
struct CpuSlotState {
    initialized: bool,
    alpha: Option<CpuAlphaMode>,
    pending: SlotPendingDamage,
}

/// Per-slot buffer-age damage tracker for 1-, 2-, or 3-buffered CPU presentation backends
/// (Win32/Headless single-buffer, X11 double-buffered MIT-SHM, Wayland multi-slot `wl_shm`).
///
/// Guarantees:
/// - Any newly allocated, resized, alpha-mode-changed, or invalidated slot always receives a
///   `Full` copy before presentation so uninitialized backing pixels can never leak.
/// - When reusing an older initialized slot (e.g. buffer age 2 on double buffering), the slot's
///   copy plan is the union of all damage committed to other slots since its last update plus the
///   current frame's damage, while the surface damage emitted to the compositor/server stays
///   scoped to the current frame's delta.
#[derive(Debug, Clone)]
pub(super) struct CpuSlotDamageTracker<const N: usize> {
    dims: (u32, u32),
    surface_presented: bool,
    slots: [CpuSlotState; N],
}

impl<const N: usize> Default for CpuSlotDamageTracker<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> CpuSlotDamageTracker<N> {
    #[must_use]
    pub(super) fn new() -> Self {
        Self {
            dims: (0, 0),
            surface_presented: false,
            slots: std::array::from_fn(|_| CpuSlotState::default()),
        }
    }

    pub(super) fn invalidate_all(&mut self) {
        self.surface_presented = false;
        for slot in &mut self.slots {
            slot.initialized = false;
            slot.alpha = None;
            slot.pending = SlotPendingDamage::Full;
        }
    }

    #[allow(dead_code)]
    pub(super) fn invalidate_slot(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.initialized = false;
            slot.alpha = None;
            slot.pending = SlotPendingDamage::Full;
        }
    }

    /// Computes `(slot_copy_plan, surface_damage_plan)` for presenting `damage` into `slots[idx]`.
    pub(super) fn plan_slot(
        &mut self,
        idx: usize,
        w: u32,
        h: u32,
        alpha: CpuAlphaMode,
        damage: Option<&[[u32; 4]]>,
    ) -> (CpuDamagePlan, CpuDamagePlan) {
        if self.dims != (w, h) {
            self.invalidate_all();
            self.dims = (w, h);
        }
        let frame_plan = normalize_cpu_damage(w, h, damage);
        if !self.surface_presented {
            return (CpuDamagePlan::Full, CpuDamagePlan::Full);
        }
        if matches!(frame_plan, CpuDamagePlan::Empty) {
            return (CpuDamagePlan::Empty, CpuDamagePlan::Empty);
        }
        let slot = &self.slots[idx];
        if !slot.initialized || slot.alpha != Some(alpha) {
            return (CpuDamagePlan::Full, frame_plan);
        }
        let copy_plan = match (&slot.pending, &frame_plan) {
            (SlotPendingDamage::Full, _) | (_, CpuDamagePlan::Full) => CpuDamagePlan::Full,
            (SlotPendingDamage::Clean, CpuDamagePlan::Rects(rects)) => {
                CpuDamagePlan::Rects(rects.clone())
            }
            (SlotPendingDamage::Rects(prev), CpuDamagePlan::Rects(curr)) => {
                let mut merged =
                    Vec::with_capacity((prev.len() + curr.len()).min(CPU_DAMAGE_MAX_RECTS + 1));
                let mut overflow = false;
                for &r in prev.iter().chain(curr.iter()) {
                    if let Some(clipped) = clip_damage_rect(r, w, h) {
                        push_coalesced_damage_rect(&mut merged, clipped);
                        if merged.len() > CPU_DAMAGE_MAX_RECTS {
                            overflow = true;
                            break;
                        }
                    }
                }
                if overflow {
                    CpuDamagePlan::Full
                } else {
                    finalize_damage_rects(w, h, merged)
                }
            }
            (_, CpuDamagePlan::Empty) => CpuDamagePlan::Empty,
        };
        (copy_plan, frame_plan)
    }

    /// Commits a successful presentation of `slots[idx]`, clearing its pending damage and
    /// accumulating `surface_plan` into every other initialized slot's buffer-age history.
    pub(super) fn mark_presented(
        &mut self,
        idx: usize,
        w: u32,
        h: u32,
        alpha: CpuAlphaMode,
        surface_plan: &CpuDamagePlan,
    ) {
        self.dims = (w, h);
        self.surface_presented = true;
        self.slots[idx].initialized = true;
        self.slots[idx].alpha = Some(alpha);
        self.slots[idx].pending = SlotPendingDamage::Clean;
        for (j, other) in self.slots.iter_mut().enumerate() {
            if j == idx || !other.initialized {
                continue;
            }
            match surface_plan {
                CpuDamagePlan::Empty => {}
                CpuDamagePlan::Full => other.pending = SlotPendingDamage::Full,
                CpuDamagePlan::Rects(rects) => match &mut other.pending {
                    SlotPendingDamage::Full => {}
                    SlotPendingDamage::Clean => {
                        other.pending = SlotPendingDamage::Rects(rects.clone());
                    }
                    SlotPendingDamage::Rects(existing) => {
                        let mut overflow = false;
                        for &r in rects {
                            if let Some(clipped) = clip_damage_rect(r, w, h) {
                                push_coalesced_damage_rect(existing, clipped);
                                if existing.len() > CPU_DAMAGE_MAX_RECTS {
                                    overflow = true;
                                    break;
                                }
                            }
                        }
                        if overflow
                            || matches!(
                                finalize_damage_rects(w, h, existing.clone()),
                                CpuDamagePlan::Full
                            )
                        {
                            other.pending = SlotPendingDamage::Full;
                        }
                    }
                },
            }
        }
    }
}

/// Converts a single clipped `[x, y, rw, rh]` pixel rectangle from tight-pitch `RGBA8` (`dims =
/// (src_w, src_h)`) into `dst_bgra` (stride `dst_stride_bytes`), returning the number of pixels
/// converted.
#[allow(dead_code)]
pub(super) fn rgba8_to_bgra8_for_surface_rect(
    src_rgba: &[u8],
    dims: (u32, u32),
    dst_bgra: &mut [u8],
    dst_stride_bytes: usize,
    rect: [u32; 4],
    alpha: CpuAlphaMode,
    surface: CpuSurfaceAlpha,
) -> usize {
    let (src_w, src_h) = dims;
    let Some([rx, ry, rw, rh]) = clip_damage_rect(rect, src_w, src_h) else {
        return 0;
    };
    let src_stride = (src_w as usize).saturating_mul(4);
    let row_bytes = (rw as usize).saturating_mul(4);
    let x_byte = (rx as usize).saturating_mul(4);
    for row in ry..(ry + rh) {
        let src_off = (row as usize)
            .saturating_mul(src_stride)
            .saturating_add(x_byte);
        let dst_off = (row as usize)
            .saturating_mul(dst_stride_bytes)
            .saturating_add(x_byte);
        if let (Some(src_row), Some(dst_row)) = (
            src_rgba.get(src_off..src_off + row_bytes),
            dst_bgra.get_mut(dst_off..dst_off + row_bytes),
        ) {
            rgba8_to_bgra8_for_surface_slice(src_row, alpha, surface, dst_row);
        }
    }
    (rw as usize).saturating_mul(rh as usize)
}

/// Converts `src_rgba` into `dst_bgra` for every pixel covered by `plan`, returning the number of
/// pixels converted.
#[allow(dead_code)]
pub(super) fn rgba8_to_bgra8_for_surface_plan(
    src_rgba: &[u8],
    dims: (u32, u32),
    dst_bgra: &mut [u8],
    dst_stride_bytes: usize,
    plan: &CpuDamagePlan,
    alpha: CpuAlphaMode,
    surface: CpuSurfaceAlpha,
) -> usize {
    let (src_w, src_h) = dims;
    let src_stride = (src_w as usize).saturating_mul(4);
    match plan {
        CpuDamagePlan::Empty => 0,
        CpuDamagePlan::Full => {
            if dst_stride_bytes == src_stride && dst_bgra.len() >= src_rgba.len() {
                rgba8_to_bgra8_for_surface_slice(
                    src_rgba,
                    alpha,
                    surface,
                    &mut dst_bgra[..src_rgba.len()],
                );
                (src_w as usize).saturating_mul(src_h as usize)
            } else {
                rgba8_to_bgra8_for_surface_rect(
                    src_rgba,
                    dims,
                    dst_bgra,
                    dst_stride_bytes,
                    [0, 0, src_w, src_h],
                    alpha,
                    surface,
                )
            }
        }
        CpuDamagePlan::Rects(rects) => {
            let mut converted = 0usize;
            for &rect in rects {
                converted = converted.saturating_add(rgba8_to_bgra8_for_surface_rect(
                    src_rgba,
                    dims,
                    dst_bgra,
                    dst_stride_bytes,
                    rect,
                    alpha,
                    surface,
                ));
            }
            converted
        }
    }
}

/// Copies `src_rgba` into tight-pitch `dst_rgba` for every pixel covered by `plan`.
fn copy_rgba8_plan(src_rgba: &[u8], w: u32, h: u32, dst_rgba: &mut Vec<u8>, plan: &CpuDamagePlan) {
    match plan {
        CpuDamagePlan::Empty => {}
        CpuDamagePlan::Full => {
            dst_rgba.resize(src_rgba.len(), 0);
            dst_rgba.copy_from_slice(src_rgba);
        }
        CpuDamagePlan::Rects(rects) => {
            if dst_rgba.len() != src_rgba.len() {
                dst_rgba.resize(src_rgba.len(), 0);
                dst_rgba.copy_from_slice(src_rgba);
                return;
            }
            let stride = (w as usize).saturating_mul(4);
            for &rect in rects {
                if let Some([rx, ry, rw, rh]) = clip_damage_rect(rect, w, h) {
                    let row_bytes = (rw as usize).saturating_mul(4);
                    let x_byte = (rx as usize).saturating_mul(4);
                    for row in ry..(ry + rh) {
                        let off = (row as usize).saturating_mul(stride).saturating_add(x_byte);
                        if let (Some(src_row), Some(dst_row)) = (
                            src_rgba.get(off..off + row_bytes),
                            dst_rgba.get_mut(off..off + row_bytes),
                        ) {
                            dst_row.copy_from_slice(src_row);
                        }
                    }
                }
            }
        }
    }
}

/// Top-down Win32 DIB slice parameters for blitting a single clipped `[x, y, rw, rh]` sub-rect
/// via `StretchDIBits` with `ySrc = 0` and `biHeight = -(rh as i32)`.
///
/// Shifting `lpvBits` by `byte_offset = ry * buf_w * 4` and setting `biHeight = -(rh as i32)`
/// keeps `ySrc == 0 && SrcHeight == |biHeight|`, avoiding GDI top-down vs bottom-up `ySrc`
/// driver discrepancies across Windows versions and Wine.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Win32DibSubrect {
    pub(super) byte_offset: usize,
    pub(super) bmi_width: i32,
    pub(super) bmi_height: i32,
    pub(super) dest_x: i32,
    pub(super) dest_y: i32,
    pub(super) src_x: i32,
    pub(super) src_y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_dib_subrect_params(
    buf_w: u32,
    buf_h: u32,
    rect: [u32; 4],
) -> Option<Win32DibSubrect> {
    let [rx, ry, rw, rh] = clip_damage_rect(rect, buf_w, buf_h)?;
    let bmi_width = i32::try_from(buf_w).ok()?;
    let width = i32::try_from(rw).ok()?;
    let height = i32::try_from(rh).ok()?;
    let bmi_height = height.checked_neg()?;
    let dest_x = i32::try_from(rx).ok()?;
    let dest_y = i32::try_from(ry).ok()?;
    let byte_offset = (ry as usize).checked_mul(buf_w as usize)?.checked_mul(4)?;
    Some(Win32DibSubrect {
        byte_offset,
        bmi_width,
        bmi_height,
        dest_x,
        dest_y,
        src_x: dest_x,
        src_y: 0,
        width,
        height,
    })
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[allow(dead_code)]
pub(super) fn rgba_to_bgra(rgba: &[u8], out: &mut Vec<u8>) {
    rgba8_to_premul_bgra8(rgba, CpuAlphaMode::Premultiplied, out);
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn decode_win32_unicode_clipboard(words: &[u16]) -> Option<String> {
    let nul = words.iter().position(|&w| w == 0)?;
    String::from_utf16(&words[..nul]).ok()
}

/// Minimum Windows 11 22H2 build number supporting `DWMWA_SYSTEMBACKDROP_TYPE` (attr 38).
#[cfg(any(target_os = "windows", test))]
pub(super) const WIN11_22H2_BUILD: u32 = 22_621;

/// True iff the Windows version supports `DWMWA_SYSTEMBACKDROP_TYPE` (Win11 22H2 build 22621+).
#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_supports_system_backdrop(major: u32, build: u32) -> bool {
    major > 10 || (major == 10 && build >= WIN11_22H2_BUILD)
}

/// Computes Windows [`crate::Backdrop`] capability from DWM availability and true OS version.
///
/// Windows 10 (and Windows 11 21H2, build < 22621) lack `DWMWA_SYSTEMBACKDROP_TYPE`; extending
/// DWM frames into the client area without a system backdrop or DComp alpha swapchain paints
/// washed-out gray glass over the window, so older builds report [`crate::Backdrop::Opaque`].
#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_backdrop_cap(has_dwm: bool, major: u32, build: u32) -> crate::Backdrop {
    if has_dwm && win32_supports_system_backdrop(major, build) {
        crate::Backdrop::Frosted
    } else {
        crate::Backdrop::Opaque
    }
}

/// Returns the `DwmSetWindowAttribute` ID for `DWMWA_USE_IMMERSIVE_DARK_MODE`:
/// `20` on Windows 10 2004+ (build >= 19041) / Windows 11, `19` on Windows 10 1903/1909
/// (build >= 18362), or `None` on earlier builds.
#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_dark_mode_attr(major: u32, build: u32) -> Option<u32> {
    if major > 10 || (major == 10 && build >= 19_041) {
        Some(20)
    } else if major == 10 && build >= 18_362 {
        Some(19)
    } else {
        None
    }
}

/// True iff `vk` is a pure Windows modifier virtual key (`Shift`, `Ctrl`, `Alt`, `LWin`/`RWin`,
/// and left/right modifier variants). Modifier presses/releases only update modifier state and
/// must never be forwarded as unclaimed keys or evict keyboard focus.
#[cfg(any(target_os = "windows", test))]
pub(super) const fn is_win_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

#[cfg(any(target_os = "windows", test))]
pub(super) const DLGC_WANTARROWS: isize = 0x0001;
#[cfg(any(target_os = "windows", test))]
pub(super) const DLGC_WANTALLKEYS: isize = 0x0004;
#[cfg(any(target_os = "windows", test))]
pub(super) const DLGC_WANTCHARS: isize = 0x0080;
#[cfg(any(target_os = "windows", test))]
pub(super) const MA_ACTIVATE: isize = 1;

/// `WM_GETDLGCODE` response so Delphi VCL / dialog-loop DAW wrappers (such as FL Studio) deliver
/// arrows, Spacebar, and character keys instead of swallowing them at the host frame.
#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_dlg_code(is_top_level: bool, wants_any_key: bool) -> isize {
    if is_top_level || wants_any_key {
        DLGC_WANTALLKEYS | DLGC_WANTCHARS | DLGC_WANTARROWS
    } else {
        0
    }
}

/// Outcome of decoding a Win32 `WM_UNICHAR` `wParam`.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Win32UniChar {
    /// `UNICODE_NOCHAR` (`0xFFFF`) probe — `WndProc` must return `TRUE` (`1`).
    NoCharHandshake,
    /// Valid Unicode scalar value (BMP or astral) to deliver as text input.
    Scalar(char),
    /// Surrogate or out-of-range code unit — ignored.
    Invalid,
}

/// Decodes a Win32 `WM_CHAR` UTF-16 code unit, pairing high and low surrogates across messages.
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_decode_utf16_char(high_surrogate: &mut Option<u16>, code: u16) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&code) {
        *high_surrogate = Some(code);
        None
    } else if (0xDC00..=0xDFFF).contains(&code) {
        high_surrogate.take().and_then(|hi| {
            let scalar = 0x1_0000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(code) - 0xDC00));
            char::from_u32(scalar)
        })
    } else {
        *high_surrogate = None;
        char::from_u32(u32::from(code))
    }
}

/// Decodes a Win32 `WM_UNICHAR` `wParam`, recognizing the `UNICODE_NOCHAR` (`0xFFFF`) handshake
/// and rejecting UTF-16 surrogate halves / out-of-range scalars.
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_decode_unichar(wp: usize) -> Win32UniChar {
    const UNICODE_NOCHAR: usize = 0xFFFF;
    if wp == UNICODE_NOCHAR {
        return Win32UniChar::NoCharHandshake;
    }
    match u32::try_from(wp).ok().and_then(char::from_u32) {
        Some(ch) => Win32UniChar::Scalar(ch),
        None => Win32UniChar::Invalid,
    }
}

/// RAII scope guard that unconditionally restores saved state (e.g., Win32 thread DPI awareness
/// context) on every exit path, including early returns and unwinds.
#[cfg(any(target_os = "windows", test))]
pub(super) struct ScopeRestore<F: FnOnce()>(Option<F>);

#[cfg(any(target_os = "windows", test))]
impl<F: FnOnce()> ScopeRestore<F> {
    pub(super) const fn new(restore: Option<F>) -> Self {
        Self(restore)
    }
}

#[cfg(any(target_os = "windows", test))]
impl<F: FnOnce()> Drop for ScopeRestore<F> {
    fn drop(&mut self) {
        if let Some(restore) = self.0.take() {
            restore();
        }
    }
}

/// Reentrancy-safe Win32 OLE `IDropTarget` state bridge.
///
/// Foreign COM calls (`IDataObject::QueryGetData`, `IDataObject::GetData`, `ReleaseStgMedium`)
/// can pump Win32 messages and synchronously deliver `WM_DESTROY`, detaching the window state
/// and triggering `RevokeDragDrop` / `Release`. Storing `state` and `has_files` in `Cell`
/// alongside an atomic `detached` flag guarantees:
/// - No Rust `&mut` borrow of the drop target or editor state stays live across foreign COM calls.
/// - Editor state is always re-validated (`!detached && !state.is_null()`) *after* returning from
///   foreign COM calls before touching `S`.
#[cfg(any(target_os = "windows", test))]
pub(super) struct OleDropSlot<S> {
    pub(super) detached: std::sync::atomic::AtomicBool,
    pub(super) state: std::cell::Cell<*mut S>,
    pub(super) has_files: std::cell::Cell<bool>,
}

#[cfg(any(target_os = "windows", test))]
impl<S> OleDropSlot<S> {
    pub(super) const fn new(state: *mut S) -> Self {
        Self {
            detached: std::sync::atomic::AtomicBool::new(false),
            state: std::cell::Cell::new(state),
            has_files: std::cell::Cell::new(false),
        }
    }

    pub(super) fn detach(&self) {
        self.detached.store(true, Ordering::Release);
        self.state.set(std::ptr::null_mut());
        self.has_files.set(false);
    }

    #[must_use]
    pub(super) fn state_ptr(&self) -> Option<*mut S> {
        if self.detached.load(Ordering::Acquire) {
            return None;
        }
        let ptr = self.state.get();
        (!ptr.is_null()).then_some(ptr)
    }

    /// Runs `foreign` with zero active borrows of `Self` or `S`, then re-validates attachment
    /// before invoking `apply`. Returns `None` if detached before or reentrantly during `foreign`.
    ///
    /// # Safety
    /// `slot_ptr` must remain valid for the entire duration of this call (guaranteed by holding
    /// an owning COM `AddRef`/`Release` guard on the enclosing drop target).
    pub(super) unsafe fn run_after_foreign_call<R, T, F, G>(
        slot_ptr: *const Self,
        foreign: F,
        apply: G,
    ) -> Option<R>
    where
        F: FnOnce() -> T,
        G: FnOnce(&Self, *mut S, T) -> R,
    {
        let _ = unsafe { &*slot_ptr }.state_ptr()?;
        let foreign_result = foreign();
        let slot = unsafe { &*slot_ptr };
        let state = slot.state_ptr()?;
        Some(apply(slot, state, foreign_result))
    }
}

/// Generates a per-version, per-dylib-address unique Objective-C class identifier so multiple
/// plugin binaries loaded into one DAW host never collide in `libobjc`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_unique_objc_class_name(
    prefix: &str,
    pkg_version: &str,
    symbol_addr: usize,
) -> String {
    // 64-bit FNV-1a hash over version + symbol address to keep class names compact and collision-free.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in pkg_version.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for b in (symbol_addr as u64).to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let ver_clean: String = pkg_version
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{prefix}_v{ver_clean}_{hash:016x}_{symbol_addr:x}")
}

/// Applies a decoded non-control `WM_CHAR` / `WM_UNICHAR` onto the pending Win32 event queue.
///
/// Merges into an immediately preceding `KeyDown` when still queued; suppresses a duplicate
/// `WM_CHAR(' ')` when `WM_KEYDOWN(VK_SPACE)` already emitted `NativeKey::Space` before a
/// `poll_events` drain; and maps any standalone `' '` to `NativeKey::Space` (never `Char(' ')`).
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_apply_char_queue(
    events: &mut NativeInputQueue,
    last_keydown_vk: &mut Option<u32>,
    ch: char,
    mods: NativeMods,
) {
    if ch.is_control() {
        return;
    }
    if let Some(NativeEvent::KeyDown { text, .. }) = events.last_mut()
        && text.is_empty()
    {
        text.push(ch);
        *last_keydown_vk = None;
        return;
    }
    if ch == ' ' && *last_keydown_vk == Some(0x20) {
        *last_keydown_vk = None;
        return;
    }
    *last_keydown_vk = None;
    let key = if ch == ' ' {
        NativeKey::Space
    } else {
        NativeKey::Char(ch)
    };
    events.push(NativeEvent::KeyDown {
        key,
        code: None,
        text: ch.to_string(),
        mods,
        repeat: false,
    });
}

#[cfg(test)]
pub(super) fn win32_apply_char(
    events: &mut Vec<NativeEvent>,
    last_keydown_vk: &mut Option<u32>,
    ch: char,
    mods: NativeMods,
) {
    let mut q = NativeInputQueue {
        events: std::mem::take(events),
        ..NativeInputQueue::new()
    };
    win32_apply_char_queue(&mut q, last_keydown_vk, ch, mods);
    *events = q.events;
}

/// Builds a sanitized per-user lock file path inside `dir` (or [`std::env::temp_dir`] when `None`).
#[cfg(unix)]
fn unix_mutex_lock_path_in(dir: Option<&std::path::Path>, name: &str) -> std::path::PathBuf {
    // SAFETY: `geteuid` is an infallible POSIX syscall returning the caller's effective UID.
    let uid = unsafe {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        geteuid()
    };
    let mut sanitized = String::with_capacity(name.len().min(96));
    for ch in name.chars().take(96) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    if sanitized.is_empty() {
        sanitized.push_str("default");
    }
    // Append a 64-bit FNV-1a hash of the full raw name so distinct names that collide after
    // sanitization or truncation still map to distinct lock files.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let filename = format!("morf-mutex-{uid}-{sanitized}-{hash:016x}.lock");
    match dir {
        Some(base) => base.join(filename),
        None => std::env::temp_dir().join(filename),
    }
}

/// Builds a sanitized per-user lock file path under [`std::env::temp_dir`].
#[cfg(unix)]
fn unix_mutex_lock_path(name: &str) -> std::path::PathBuf {
    unix_mutex_lock_path_in(None, name)
}

/// Exclusive `flock`-backed cross-process and cross-DLL mutex handle on Unix (macOS and Linux).
///
/// The lock file is intentionally never unlinked on drop so concurrent openers always synchronize
/// on the same inode. Dropping `_file` closes the file descriptor and releases the kernel lock;
/// process termination (including `SIGKILL`) releases it automatically as well.
#[cfg(unix)]
#[derive(Debug)]
struct UnixNamedMutex {
    _file: std::fs::File,
}

#[cfg(unix)]
impl UnixNamedMutex {
    fn acquire(dir: Option<&std::path::Path>, name: &str, timeout_ms: u32) -> Option<Self> {
        use std::fs::{OpenOptions, TryLockError};
        use std::os::unix::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};

        let open_lock = |path: &std::path::Path| {
            // `std::fs::OpenOptions` sets `O_CLOEXEC` on Unix; combine with `O_CREAT | O_RDWR` and `0o600`.
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
        };
        let file = if let Some(base) = dir {
            let _ = std::fs::create_dir_all(base);
            open_lock(&unix_mutex_lock_path_in(Some(base), name))
                .or_else(|_| open_lock(&unix_mutex_lock_path(name)))
                .ok()?
        } else {
            open_lock(&unix_mutex_lock_path(name)).ok()?
        };

        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let poll_step = Duration::from_millis(5);
        loop {
            match file.try_lock() {
                Ok(()) => return Some(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return None;
                    }
                    std::thread::sleep(poll_step.min(deadline - now));
                }
                Err(TryLockError::Error(_)) => return None,
            }
        }
    }
}

/// RAII guard for an OS-level named mutex (Windows `CreateMutexW`, Unix `flock` lock file).
///
/// Serializes cross-DLL and cross-process critical sections (such as GPU crash-sentinel probing
/// across multiple plugin binaries loaded inside the same DAW host process).
///
/// Intentionally `!Send` and `!Sync`: on Windows, `ReleaseMutex` MUST run on the acquiring thread.
#[derive(Debug)]
pub struct NamedMutexGuard {
    #[cfg(target_os = "windows")]
    _inner: win32::Win32NamedMutex,
    #[cfg(unix)]
    _inner: Option<UnixNamedMutex>,
    _not_send: std::marker::PhantomData<*mut ()>,
}

/// Acquires an OS-level named mutex with a bounded wait timeout in milliseconds.
///
/// Uses `CreateMutexW` on Windows and an exclusive `flock(LOCK_EX | LOCK_NB)` lock file under
/// [`std::env::temp_dir`] on Unix (macOS and Linux). On other platforms this returns an immediate
/// no-op guard.
#[must_use]
#[cfg_attr(not(any(target_os = "windows", unix)), allow(unused_variables))]
pub fn acquire_named_mutex(name: &str, timeout_ms: u32) -> NamedMutexGuard {
    NamedMutexGuard {
        #[cfg(target_os = "windows")]
        _inner: win32::Win32NamedMutex::acquire(name, timeout_ms),
        #[cfg(unix)]
        _inner: UnixNamedMutex::acquire(None, name, timeout_ms),
        _not_send: std::marker::PhantomData,
    }
}

/// Acquires an OS-level named mutex, co-locating the Unix `flock` lock file inside `dir` so
/// sandboxed hosts (such as AUv3 or Flatpak DAWs) share the same lock file as the guarded state.
///
/// Falls back to [`std::env::temp_dir`] if `dir` cannot be created or opened on Unix. On Windows,
/// delegates to the standard kernel named mutex (`CreateMutexW`).
#[must_use]
#[cfg_attr(not(unix), allow(unused_variables))]
pub fn acquire_named_mutex_in(
    dir: Option<&std::path::Path>,
    name: &str,
    timeout_ms: u32,
) -> NamedMutexGuard {
    NamedMutexGuard {
        #[cfg(target_os = "windows")]
        _inner: win32::Win32NamedMutex::acquire(name, timeout_ms),
        #[cfg(unix)]
        _inner: UnixNamedMutex::acquire(dir, name, timeout_ms),
        _not_send: std::marker::PhantomData,
    }
}

/// Enumerates active desktop display output identifiers suitable for [`crate::DockOptions::output`]:
/// - **Windows**: Win32 `MONITORINFOEXW::szDevice` names via `EnumDisplayMonitors` (e.g. `"\\\\.\\DISPLAY1"`).
/// - **macOS**: AppKit `NSScreen::localizedName` strings across `NSScreen::screens`.
/// - **Linux**: Wayland output names (`wl_output::name` / `zxdg_output_v1::name`) when a Wayland
///   session is active, falling back to XRandR output names on X11 (e.g. `"DP-1"`, `"HDMI-A-1"`).
#[must_use]
pub fn dock_outputs() -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        win32::dock_outputs()
    }
    #[cfg(target_os = "macos")]
    {
        macos::dock_outputs()
    }
    #[cfg(target_os = "linux")]
    {
        let wl = wayland::dock_outputs();
        if !wl.is_empty() {
            wl
        } else {
            x11::dock_outputs()
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

/// Error returned by safe macOS main-runloop execution helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainThreadError {
    /// Current target OS does not use an AppKit main-thread runloop pump (no-op on non-macOS).
    UnsupportedPlatform,
    /// `CFRunLoopGetMain()` or CoreFoundation source/timer creation was unavailable.
    RunLoopUnavailable,
    /// Synchronous `run_on_main_thread` exceeded the caller-supplied timeout.
    TimedOut,
    /// Main-thread task channel closed before producing a result.
    Closed,
}

impl fmt::Display for MainThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for MainThreadError {}

/// Next scheduling action returned by a [`MainThreadPump`] step callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainThreadStep {
    /// Disarm the repeating timer (true 0 Hz sleep until woken via [`MainThreadWaker::wake`]).
    Idle,
    /// Schedule the next `CFRunLoopTimer` wakeup after `Duration`.
    After(std::time::Duration),
    /// Stop the pump, detach from `CFRunLoopGetMain()`, and drop main-thread state.
    Close,
}

/// Thread-safe (`Clone + Send + Sync + 'static`) wakeup and timer handle for a [`MainThreadPump`].
#[derive(Clone, Debug)]
pub struct MainThreadWaker {
    #[cfg(target_os = "macos")]
    inner: Option<Arc<macos::MacPumpShared>>,
}

impl MainThreadWaker {
    /// Creates an inert no-op waker (useful for tests or non-macOS code paths).
    #[must_use]
    pub const fn noop() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            inner: None,
        }
    }

    #[cfg(target_os = "macos")]
    const fn from_mac(shared: Arc<macos::MacPumpShared>) -> Self {
        Self {
            inner: Some(shared),
        }
    }

    #[cfg(target_os = "macos")]
    fn mac_pump_shared(&self) -> Option<&Arc<macos::MacPumpShared>> {
        self.inner.as_ref()
    }

    /// Signals `CFRunLoopSource` and wakes `CFRunLoopGetMain()` from any thread (no-op if closed or non-macOS).
    pub fn wake(&self) {
        #[cfg(target_os = "macos")]
        if let Some(s) = &self.inner {
            s.wake();
        }
    }

    /// Arms or disarms (`None`) the pump's `CFRunLoopTimer` on `CFRunLoopGetMain()` from any thread.
    #[allow(unused_variables)]
    pub fn set_next_fire(&self, after: Option<std::time::Duration>) {
        #[cfg(target_os = "macos")]
        if let Some(s) = &self.inner {
            s.set_next_fire(after);
        }
    }

    /// Returns `true` while the associated [`MainThreadPump`] remains active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.inner.as_ref().is_some_and(|s| s.is_active())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}

/// Safe cross-platform handle driving main-thread UI/panel state on macOS via `CFRunLoopSource`
/// and `CFRunLoopTimer` attached to `CFRunLoopGetMain()` in `kCFRunLoopCommonModes`.
///
/// - `S` is constructed, stepped, and dropped **exclusively on the macOS main thread**, so `S`
///   does **not** need to implement `Send` (allowing `!Send` `NativeWindow` / `MorfEditor` panels
///   to be hosted safely from any thread or outlive DAW `gui_destroy`).
/// - Dropping `MainThreadPump` automatically schedules clean main-thread teardown unless
///   [`MainThreadPump::detach`] was called.
#[derive(Debug)]
pub struct MainThreadPump {
    waker: MainThreadWaker,
    detached: bool,
}

impl MainThreadPump {
    /// True on macOS where `CFRunLoopGetMain()` backs [`MainThreadPump`]; `false` on other platforms.
    #[must_use]
    pub const fn is_supported() -> bool {
        cfg!(target_os = "macos")
    }

    /// True when the calling thread is the macOS main thread (`MainThreadMarker::new().is_some()`).
    #[must_use]
    pub fn is_main_thread() -> bool {
        is_macos_main_thread()
    }

    /// Installs a push-driven + timer-paced state machine onto `CFRunLoopGetMain()` in
    /// `kCFRunLoopCommonModes` on macOS, or returns [`MainThreadError::UnsupportedPlatform`] on non-macOS.
    #[allow(unused_variables)]
    pub fn spawn<S: 'static>(
        init: impl FnOnce(MainThreadWaker) -> S + Send + 'static,
        step: impl FnMut(&mut S) -> MainThreadStep + Send + 'static,
    ) -> Result<Self, MainThreadError> {
        #[cfg(target_os = "macos")]
        {
            let shared = macos::MacPumpShared::spawn(init, step)?;
            Ok(Self {
                waker: MainThreadWaker::from_mac(shared),
                detached: false,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(MainThreadError::UnsupportedPlatform)
        }
    }

    /// Returns a cloneable [`MainThreadWaker`] that can wake or re-arm the pump from any thread.
    #[must_use]
    pub fn waker(&self) -> MainThreadWaker {
        self.waker.clone()
    }

    /// Signals an immediate main-runloop step from any thread.
    pub fn wake(&self) {
        self.waker.wake();
    }

    /// Updates or disarms (`None`) the pump's next timer deadline on `CFRunLoopGetMain()`.
    pub fn set_next_fire(&self, after: Option<std::time::Duration>) {
        self.waker.set_next_fire(after);
    }

    /// Returns `true` while the pump has not closed.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.waker.is_active()
    }

    /// Stops the pump and tears down `S` on the macOS main thread.
    pub fn close(&self) {
        #[cfg(target_os = "macos")]
        if let Some(s) = &self.waker.inner {
            s.close();
        }
    }

    /// Detaches lifetime ownership so the pump continues running on `CFRunLoopGetMain()` (e.g. after
    /// DAW `gui_destroy`) until its `step` callback returns [`MainThreadStep::Close`].
    pub fn detach(mut self) -> MainThreadWaker {
        self.detached = true;
        self.waker.clone()
    }
}

impl Drop for MainThreadPump {
    fn drop(&mut self) {
        if !self.detached {
            self.close();
        }
    }
}

/// Returns `true` iff the current thread is the macOS AppKit main thread (`false` on non-macOS).
#[must_use]
pub fn is_macos_main_thread() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_main_thread()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Schedules a one-shot closure onto `CFRunLoopGetMain()` in `kCFRunLoopCommonModes` on macOS
/// without blocking the caller; returns [`MainThreadError::UnsupportedPlatform`] on non-macOS.
#[allow(unused_variables)]
pub fn dispatch_on_main_thread(
    task: impl FnOnce() + Send + 'static,
) -> Result<(), MainThreadError> {
    #[cfg(target_os = "macos")]
    {
        macos::dispatch_on_main(task)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(MainThreadError::UnsupportedPlatform)
    }
}

/// Runs `task` synchronously on the macOS main thread (inline if already on the main thread, or via
/// `CFRunLoopGetMain()` in `kCFRunLoopCommonModes` with optional bounded `timeout`); returns
/// [`MainThreadError::UnsupportedPlatform`] on non-macOS.
#[allow(unused_variables)]
pub fn run_on_main_thread<R: Send + 'static>(
    timeout: Option<std::time::Duration>,
    task: impl FnOnce() -> R + Send + 'static,
) -> Result<R, MainThreadError> {
    #[cfg(target_os = "macos")]
    {
        macos::run_on_main(timeout, task)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(MainThreadError::UnsupportedPlatform)
    }
}

/// Converts a Win32 window DPI (`96 = 1.0x`) into a scale factor clamped to `[0.25, 8.0]`.
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_scale_for_dpi(dpi: u32) -> f64 {
    (f64::from(dpi) / 96.0).clamp(0.25, 8.0)
}

/// Reconciles a re-polled Win32 window DPI against `scale` (used in monitor polling on
/// `poll_events`/`refresh_hz` for child HWNDs inside PMv1 DAW hosts that never receive
/// `WM_WINDOWPOSCHANGED` or `WM_DPICHANGED_AFTERPARENT`, as well as `WM_WINDOWPOSCHANGED`,
/// `WM_DISPLAYCHANGE`, and `WM_DPICHANGED*`).
///
/// Ignores `None` / zero DPI readings so query failures never snap scale to `1.0` or `0.25`,
/// respects any active host DPI override via [`ScaleState::on_os_scale`], and returns
/// `Some(new_scale)` only when the effective scale actually changed (preventing `SetWindowPos` ->
/// `WM_WINDOWPOSCHANGED` feedback loops).
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_sync_dpi_change(scale: &mut ScaleState, dpi: Option<u32>) -> Option<f64> {
    let dpi = dpi.filter(|&d| d > 0)?;
    scale.on_os_scale(win32_scale_for_dpi(dpi), f64::EPSILON)
}

/// Checks whether a window moved to a different monitor (`current_monitor != *last_monitor`) and
/// reconciles its DPI when either the monitor changed or `always_check_dpi` is set.
///
/// Returns `(monitor_changed, dpi_scale_changed)`. When `current_monitor == 0` (lookup failed),
/// `last_monitor` is left untouched.
#[cfg(any(target_os = "windows", test))]
pub(super) fn win32_poll_monitor_dpi(
    last_monitor: &mut usize,
    current_monitor: usize,
    scale: &mut ScaleState,
    always_check_dpi: bool,
    query_dpi: impl FnOnce() -> Option<u32>,
) -> (bool, Option<f64>) {
    let mon_changed = current_monitor != 0 && current_monitor != *last_monitor;
    if mon_changed {
        *last_monitor = current_monitor;
    }
    let scale_changed = if mon_changed || always_check_dpi {
        win32_sync_dpi_change(scale, query_dpi())
    } else {
        None
    };
    (mon_changed, scale_changed)
}

/// Returns `true` when `WM_NCCREATE` should call `EnableNonClientDpiScaling(hwnd)`.
///
/// `EnableNonClientDpiScaling` is only valid for top-level windows (`(style & WS_CHILD) == 0`);
/// embedded child HWNDs must not invoke it.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) const fn win32_should_enable_non_client_dpi_scaling(style: u32) -> bool {
    const WS_CHILD: u32 = 0x4000_0000;
    (style & WS_CHILD) == 0
}

/// Embedded Win32 child window styles: `WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN` with
/// `WS_EX_NOPARENTNOTIFY` to prevent synchronous `WM_PARENTNOTIFY` deadlocks against DAW hosts.
#[cfg(any(target_os = "windows", test))]
pub(super) const fn win32_embedded_window_styles() -> (u32, u32) {
    const WS_CHILD: u32 = 0x4000_0000;
    const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    const WS_EX_NOPARENTNOTIFY: u32 = 0x0000_0004;
    (
        WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
        WS_EX_NOPARENTNOTIFY,
    )
}

/// Converts a macOS AppKit bottom-left screen rectangle `(x, y, w, h)` into top-left screen
/// coordinates using the primary screen's full height.
#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_screen_rect_to_top_left(
    rect: (f64, f64, f64, f64),
    screen_height: f64,
) -> (i32, i32, u32, u32) {
    let top_y = screen_height - (rect.1 + rect.3);
    (
        rect.0.round() as i32,
        top_y.round() as i32,
        rect.2.floor().max(1.0) as u32,
        rect.3.floor().max(1.0) as u32,
    )
}

/// Converts a top-left floating window origin `(x, y)` and logical `(w, h)` back into macOS
/// AppKit bottom-left screen coordinates for `NSPanel::initWithContentRect:`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_top_left_to_screen_origin(
    pos: (i32, i32),
    size: (u32, u32),
    screen_height: f64,
) -> (f64, f64) {
    (
        f64::from(pos.0),
        screen_height - f64::from(pos.1) - f64::from(size.1),
    )
}

/// Skips AppKit autoresizing when a host called `Editor::set_size` before resizing the superview,
/// preventing `NSViewWidthSizable | NSViewHeightSizable` from applying the `(new - old)` delta twice
/// (e.g. `760 -> 920` then `+160 -> 1080`).
#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_should_skip_autoresize(
    cur: (f64, f64),
    new_sv: (f64, f64),
    old_sv: (f64, f64),
) -> bool {
    let approx = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5;
    approx(cur, new_sv) && !approx(cur, old_sv) && !approx(old_sv, new_sv)
}

/// Unpacks signed 16-bit `(x, y)` coordinates from a Win32 mouse/wheel `lParam`
/// (preserving negative multi-monitor screen coordinates).
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) const fn win32_unpack_point(lparam: isize) -> (i32, i32) {
    ((lparam as i16) as i32, ((lparam >> 16) as i16) as i32)
}

/// Whether a Win32 `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` message should synthesize a `PointerMove`
/// before `Wheel` to refresh hover position (e.g. after `WM_MOUSELEAVE` cleared `self.pos` or when
/// wheel arrives without a preceding `WM_MOUSEMOVE`). Skipped while a button capture is active.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) fn win32_wheel_needs_pointer_move(
    tracking_mouse: bool,
    captured_mask: u8,
    last_pos: (f32, f32),
    client_pos: (f32, f32),
) -> bool {
    captured_mask == 0 && (!tracking_mouse || last_pos != client_pos)
}

/// Strips control characters and Apple Private Use Area function-key codepoints (`U+F700..=U+F8FF`,
/// e.g. `NSLeftArrowFunctionKey = U+F702`, `NSHomeFunctionKey = U+F729`, `NSEndFunctionKey = U+F72B`)
/// so AppKit navigation/function keys never leak into text input or IME commit payloads.
#[cfg(any(target_os = "macos", test))]
pub(super) fn filter_macos_event_chars(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(c))
        .collect()
}

/// Raw Win32 `GetKeyState` modifier snapshot used to build [`NativeMods`] while filtering
/// Windows' synthetic `VK_LCONTROL` (`0xA2`) + `VK_RMENU` (`0xA5`) AltGr pair on keyboard layouts
/// that actually expose an AltGr layer.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Win32KeyStates {
    pub shift: bool,
    pub ctrl: bool,
    pub lctrl: bool,
    pub rctrl: bool,
    pub alt: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub meta: bool,
    /// True when the active Win32 keyboard layout maps at least one character via `Ctrl+Alt`
    /// (`AltGr`), e.g. European / Polish / German / French / UK-Extended layouts.
    pub has_altgr_layout: bool,
}

#[cfg(any(target_os = "windows", test))]
impl Win32KeyStates {
    /// True when the active layout has AltGr and `VK_RMENU` (Right Alt / AltGr) is held together
    /// with Windows' synthetic `VK_LCONTROL` without a physical `VK_RCONTROL`.
    #[inline]
    pub(super) const fn is_altgr_active(self) -> bool {
        self.has_altgr_layout && self.ralt && self.lctrl && !self.rctrl
    }

    /// Resolves [`NativeMods`], stripping both synthetic `VK_LCONTROL` and AltGr `VK_RMENU` when
    /// AltGr is active (matching Linux X11/Wayland `ISO_Level3_Shift`, so AltGr never misfires as
    /// `Ctrl` toggle or plain `Alt+Z` Redo / `Alt+Shift`), while preserving physical `Left Alt`,
    /// `Left Ctrl + Left Alt`, `Right Ctrl + AltGr`, and non-AltGr (US) `Left Ctrl + Right Alt`.
    #[inline]
    pub(super) const fn to_native_mods(self) -> NativeMods {
        if self.is_altgr_active() {
            NativeMods {
                shift: self.shift,
                ctrl: false,
                alt: self.lalt,
                meta: self.meta,
            }
        } else {
            NativeMods {
                shift: self.shift,
                ctrl: self.ctrl || self.lctrl || self.rctrl,
                alt: self.alt || self.lalt || self.ralt,
                meta: self.meta,
            }
        }
    }
}

/// Returns `true` if a Win32 `VkKeyScanExW` result indicates `Ctrl+Alt` (`AltGr`, high-byte bits
/// `0x02 | 0x04 == 0x06`) for the queried character.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) const fn win32_vk_key_scan_indicates_altgr(scan: i16) -> bool {
    scan != -1 && (((scan >> 8) & 0x06) == 0x06)
}

/// Merges Win32 mouse/wheel message `wParam` modifier flags (`MK_SHIFT`, `MK_CONTROL`) into the
/// key-state modifiers read from `GetKeyState`.
///
/// Mouse and wheel messages carry the exact `MK_SHIFT` / `MK_CONTROL` state at message generation
/// time in `LOWORD(wParam)`, which stays accurate even when `GetKeyState` lags or messages are
/// injected via `SendMessageW`.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) const fn win32_merge_mouse_mods(mut mods: NativeMods, wparam: usize) -> NativeMods {
    const MK_SHIFT: usize = 0x0004;
    const MK_CONTROL: usize = 0x0008;
    mods.shift |= (wparam & MK_SHIFT) != 0;
    mods.ctrl |= (wparam & MK_CONTROL) != 0;
    mods
}

/// Merges `MK_SHIFT` / `MK_CONTROL` mouse flags with a [`Win32KeyStates`] snapshot without
/// re-introducing Windows' synthetic AltGr `VK_LCONTROL` bit carried in `MK_CONTROL`.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(super) const fn win32_merge_mouse_mods_from_keys(
    keys: Win32KeyStates,
    wparam: usize,
) -> NativeMods {
    const MK_SHIFT: usize = 0x0004;
    let mods = keys.to_native_mods();
    if keys.is_altgr_active() {
        NativeMods {
            shift: mods.shift || (wparam & MK_SHIFT) != 0,
            ..mods
        }
    } else {
        win32_merge_mouse_mods(mods, wparam)
    }
}

/// Detects the synthetic non-extended `VK_CONTROL` (`0x11`) key message Windows queues immediately
/// before an extended `VK_MENU` (`0x12`, Right Alt / AltGr) message with the exact same timestamp.
#[cfg(any(target_os = "windows", test))]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) const fn win32_is_synthetic_altgr_lctrl_pair(
    msg: u32,
    vk: u32,
    lparam: isize,
    time: u32,
    next_msg: u32,
    next_vk: u32,
    next_lparam: isize,
    next_time: u32,
) -> bool {
    const VK_CONTROL: u32 = 0x11;
    const VK_MENU: u32 = 0x12;
    const EXTENDED_KEY_BIT: usize = 1usize << 24;
    let is_down = matches!(msg, 0x0100 | 0x0104);
    let is_up = matches!(msg, 0x0101 | 0x0105);
    let next_matches_dir = (is_down && matches!(next_msg, 0x0100 | 0x0104))
        || (is_up && matches!(next_msg, 0x0101 | 0x0105));
    let lctrl = vk == VK_CONTROL && ((lparam as usize) & EXTENDED_KEY_BIT) == 0;
    let ralt = next_vk == VK_MENU && ((next_lparam as usize) & EXTENDED_KEY_BIT) != 0;
    next_matches_dir && lctrl && ralt && time == next_time
}

/// Resolves macOS `NativeKey` preferring `charactersIgnoringModifiers` for shortcut fidelity
/// when Option/Control alter or strip `characters`.
#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_key_from_parts(code: u16, unmodified: &str, typed: &str) -> NativeKey {
    match code {
        36 | 76 => NativeKey::Enter,
        53 => NativeKey::Escape,
        51 => NativeKey::Backspace,
        117 => NativeKey::Delete,
        114 => NativeKey::Insert,
        48 => NativeKey::Tab,
        123 => NativeKey::Left,
        124 => NativeKey::Right,
        126 => NativeKey::Up,
        125 => NativeKey::Down,
        115 => NativeKey::Home,
        119 => NativeKey::End,
        116 => NativeKey::PageUp,
        121 => NativeKey::PageDown,
        49 => NativeKey::Space,
        122 => NativeKey::F(1),
        120 => NativeKey::F(2),
        99 => NativeKey::F(3),
        118 => NativeKey::F(4),
        96 => NativeKey::F(5),
        97 => NativeKey::F(6),
        98 => NativeKey::F(7),
        100 => NativeKey::F(8),
        101 => NativeKey::F(9),
        109 => NativeKey::F(10),
        103 => NativeKey::F(11),
        111 => NativeKey::F(12),
        _ => unmodified
            .chars()
            .next()
            .or_else(|| typed.chars().next())
            .map_or(NativeKey::Unknown(u32::from(code)), NativeKey::Char),
    }
}

#[cfg(target_os = "linux")]
pub(super) mod linux_sys {
    use super::{NativeKey, NativeMods};
    use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};

    pub(super) type Ptr = *mut c_void;

    unsafe extern "C" {
        pub(super) fn dlopen(f: *const c_char, flags: c_int) -> Ptr;
        pub(super) fn dlsym(h: Ptr, s: *const c_char) -> Ptr;
        pub(super) fn dlclose(h: Ptr) -> c_int;
        pub(super) fn syscall(num: c_long, ...) -> c_long;
        pub(super) fn ftruncate(fd: c_int, length: c_long) -> c_int;
        pub(super) fn mmap(
            addr: Ptr,
            length: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: c_long,
        ) -> Ptr;
        pub(super) fn munmap(addr: Ptr, length: usize) -> c_int;
        pub(super) fn close(fd: c_int) -> c_int;
        pub(super) fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        pub(super) fn unlink(path: *const c_char) -> c_int;
        pub(super) fn getpid() -> c_int;
        pub(super) fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn eventfd(initval: c_uint, flags: c_int) -> c_int;
        fn timerfd_create(clockid: c_int, flags: c_int) -> c_int;
        fn timerfd_settime(
            fd: c_int,
            flags: c_int,
            new_value: *const ITimerSpec,
            old_value: *mut ITimerSpec,
        ) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ITimerSpec {
        it_interval: Timespec,
        it_value: Timespec,
    }

    const CLOCK_MONOTONIC: c_int = 1;
    const TFD_NONBLOCK_CLOEXEC: c_int = 0x80800;

    pub(super) fn create_wake_timerfd() -> c_int {
        // SAFETY: `timerfd_create` with `CLOCK_MONOTONIC` and `TFD_NONBLOCK | TFD_CLOEXEC` has no
        // pointer arguments and returns either a valid owned fd or `-1`.
        unsafe { timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK_CLOEXEC) }
    }

    pub(super) fn arm_timerfd_oneshot(fd: c_int, delay: std::time::Duration) -> bool {
        if fd < 0 {
            return false;
        }
        let spec = ITimerSpec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: Timespec {
                tv_sec: delay.as_secs().min(c_long::MAX as u64) as c_long,
                tv_nsec: c_long::from(delay.subsec_nanos() as i32),
            },
        };
        // SAFETY: `fd` is a valid timerfd owned by `EventFdMux`; `spec` is initialized and valid.
        unsafe { timerfd_settime(fd, 0, &spec, std::ptr::null_mut()) == 0 }
    }

    pub(super) fn disarm_timerfd(fd: c_int) {
        if fd < 0 {
            return;
        }
        let zero = ITimerSpec {
            it_interval: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
        };
        // SAFETY: `fd` is a valid timerfd owned by `EventFdMux`; `zero` is initialized and valid.
        let _ = unsafe { timerfd_settime(fd, 0, &zero, std::ptr::null_mut()) };
    }

    pub(super) fn drain_timerfd(fd: c_int) -> u64 {
        if fd < 0 {
            return 0;
        }
        let mut expirations: u64 = 0;
        // SAFETY: `fd` is a non-blocking timerfd and `expirations` is an 8-byte stack buffer.
        let n = unsafe { read(fd, (&mut expirations as *mut u64).cast(), 8) };
        if n == 8 { expirations } else { 0 }
    }

    #[repr(C)]
    pub(super) struct PollFd {
        pub(super) fd: c_int,
        pub(super) events: i16,
        pub(super) revents: i16,
    }
    pub(super) const POLLIN: i16 = 0x0001;
    pub(super) const POLLERR: i16 = 0x0008;
    pub(super) const POLLHUP: i16 = 0x0010;
    const EFD_NONBLOCK_CLOEXEC: c_int = 0x80800;

    #[derive(Debug)]
    pub(super) struct WakeFd {
        fd: c_int,
        pending: AtomicBool,
    }
    impl WakeFd {
        pub(super) fn new() -> Self {
            Self {
                fd: unsafe { eventfd(0, EFD_NONBLOCK_CLOEXEC) },
                pending: AtomicBool::new(false),
            }
        }
        pub(super) fn raw(&self) -> c_int {
            self.fd
        }
        /// One `write` per drain: repeat wakes (an audio thread every block) are an atomic swap, not a syscall.
        pub(super) fn wake(&self) {
            if self.fd >= 0 && !self.pending.swap(true, Ordering::AcqRel) {
                let v: u64 = 1;
                while unsafe { write(self.fd, (&raw const v).cast(), 8) } != 8 {
                    match std::io::Error::last_os_error().kind() {
                        std::io::ErrorKind::Interrupted => continue,
                        std::io::ErrorKind::WouldBlock => break, // already readable
                        _ => {
                            self.pending.store(false, Ordering::Release);
                            break;
                        }
                    }
                }
            }
        }
        /// Returns the number of writes consumed.
        pub(super) fn drain(&self) -> u64 {
            let mut v: u64 = 0;
            if self.fd >= 0 {
                let _ = unsafe { read(self.fd, (&mut v as *mut u64).cast(), 8) };
            }
            self.pending.store(false, Ordering::Release);
            v
        }
    }
    impl Drop for WakeFd {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe { close(self.fd) };
                self.fd = -1;
            }
        }
    }

    pub(super) fn poll_two_fds(
        primary: c_int,
        wake: &WakeFd,
        timeout_ms: Option<u32>,
    ) -> (bool, bool, bool) {
        let mut fds = [PollFd::read(primary), PollFd::read(wake.raw())];
        if !poll_readable(&mut fds, timeout_ms) {
            return (false, false, false);
        }
        let disconnected = fds[0].disconnected();
        let woke = fds[1].revents & POLLIN != 0;
        if woke {
            wake.drain();
        }
        (
            fds[0].revents & POLLIN != 0 && !disconnected,
            woke,
            disconnected,
        )
    }

    impl PollFd {
        fn read(fd: c_int) -> Self {
            Self {
                fd,
                events: POLLIN,
                revents: 0,
            }
        }
        fn disconnected(&self) -> bool {
            self.revents & (POLLHUP | POLLERR | 0x20) != 0
        }
    }

    fn poll_readable(fds: &mut [PollFd], timeout: Option<u32>) -> bool {
        if fds.iter().all(|p| p.fd < 0) {
            return false;
        }
        let start = std::time::Instant::now();
        loop {
            let ms = timeout.map_or(-1, |ms| {
                super::ceil_ms(
                    std::time::Duration::from_millis(ms.into()).saturating_sub(start.elapsed()),
                ) as c_int
            });
            let rc = unsafe { poll(fds.as_mut_ptr(), fds.len() as c_ulong, ms) };
            if rc >= 0 {
                return rc > 0;
            }
            if ms == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return false;
            }
        }
    }

    thread_local! { static POLL_SCRATCH: std::cell::RefCell<Vec<PollFd>> = const { std::cell::RefCell::new(Vec::new()) }; }

    pub(super) fn poll_many_fds_detailed(
        primary: Option<c_int>,
        extra_fds: &[c_int],
        wake: &WakeFd,
        timeout_ms: Option<u32>,
    ) -> super::WaitWake {
        poll_many_fds_detailed_with_disc(primary, extra_fds, None, wake, timeout_ms).0
    }

    pub(super) fn poll_many_fds_detailed_with_disc(
        primary: Option<c_int>,
        extra_fds: &[c_int],
        drag: Option<c_int>,
        wake: &WakeFd,
        timeout_ms: Option<u32>,
    ) -> (super::WaitWake, bool) {
        POLL_SCRATCH.with_borrow_mut(|fds| {
            fds.clear();
            fds.push(PollFd::read(primary.unwrap_or(-1)));
            fds.push(PollFd::read(wake.raw()));
            // poll permits duplicate fds. In particular a shared Wayland socket can
            // wake both the primary and its children.
            fds.extend(extra_fds.iter().copied().chain(drag).map(PollFd::read));
            if !poll_readable(fds, timeout_ms) {
                return (super::WaitWake::Timeout, false);
            }
            if fds[1].revents & POLLIN != 0 {
                wake.drain();
            }
            let kind = if fds[2..].iter().any(|p| p.revents != 0) {
                super::WaitWake::Extra
            } else {
                super::WaitWake::Primary
            };
            (kind, fds[0].disconnected())
        })
    }

    pub(super) fn poll_extra_fds(extra_fds: &[c_int], timeout_ms: Option<u32>) -> bool {
        POLL_SCRATCH.with_borrow_mut(|fds| {
            fds.clear();
            fds.extend(extra_fds.iter().copied().map(PollFd::read));
            poll_readable(fds, timeout_ms)
        })
    }

    unsafe fn probe_lib(lib: &[u8], syms: &[&[u8]]) -> bool {
        let h = unsafe { dlopen(lib.as_ptr().cast(), 1) };
        if h.is_null() {
            return false;
        }
        let ok = syms
            .iter()
            .all(|s| !unsafe { dlsym(h, s.as_ptr().cast()) }.is_null());
        unsafe { dlclose(h) };
        ok
    }

    pub fn probe_linux_display_libs() -> (bool, bool, bool) {
        unsafe {
            (
                probe_lib(b"libX11.so.6\0", &[b"XOpenDisplay\0", b"XCloseDisplay\0"]),
                probe_lib(b"libxcb.so.1\0", &[b"xcb_connect\0", b"xcb_disconnect\0"]),
                probe_lib(
                    b"libwayland-client.so.0\0",
                    &[b"wl_display_connect\0", b"wl_display_disconnect\0"],
                ),
            )
        }
    }

    pub(super) fn x11_mods(state: i32) -> NativeMods {
        NativeMods {
            shift: (state & 1) != 0,
            ctrl: (state & 4) != 0,
            alt: (state & 8) != 0,
            meta: (state & 64) != 0,
        }
    }

    pub(super) fn x11_keysym(ks: c_ulong, text: &str) -> NativeKey {
        match ks {
            0xFF0D | 0xFF8D => NativeKey::Enter,
            0xFF1B => NativeKey::Escape,
            0xFF08 => NativeKey::Backspace,
            0xFFFF | 0xFF9F => NativeKey::Delete,
            0xFF63 | 0xFF9E => NativeKey::Insert,
            0xFF09 | 0xFE20 => NativeKey::Tab,
            0xFF51 | 0xFF96 => NativeKey::Left,
            0xFF53 | 0xFF98 => NativeKey::Right,
            0xFF52 | 0xFF97 => NativeKey::Up,
            0xFF54 | 0xFF99 => NativeKey::Down,
            0xFF50 | 0xFF95 => NativeKey::Home,
            0xFF57 | 0xFF9C => NativeKey::End,
            0xFF55 | 0xFF9A => NativeKey::PageUp,
            0xFF56 | 0xFF9B => NativeKey::PageDown,
            0xFFBE..=0xFFC9 => NativeKey::F((ks - 0xFFBE + 1) as u8),
            0x0020 => NativeKey::Space,
            0x0021..=0x007E | 0x00A0..=0x00FF => {
                char::from_u32(ks as u32).map_or(NativeKey::Unknown(ks as u32), NativeKey::Char)
            }
            0x0100_0000..=0x0110_FFFF => char::from_u32((ks - 0x0100_0000) as u32)
                .map_or(NativeKey::Unknown(ks as u32), NativeKey::Char),
            _ => text
                .chars()
                .next()
                .map_or(NativeKey::Unknown(ks as u32), NativeKey::Char),
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_sys::probe_linux_display_libs;

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum Backend {
    Headless(Box<HeadlessState>),
    #[cfg(target_os = "linux")]
    X11(x11::X11Window),
    #[cfg(target_os = "linux")]
    Wayland(wayland::WaylandWindow),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Window),
    #[cfg(target_os = "macos")]
    AppKit(macos::AppKitWindow),
}

/// Point-in-time native window/layer visibility & geometry snapshot for diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowVisibilitySnapshot {
    pub view_hidden: bool,
    pub has_window: bool,
    pub occlusion_bits: u64,
    pub view_w: u32,
    pub view_h: u32,
    pub layer_w: u32,
    pub layer_h: u32,
    pub drawable_w: u32,
    pub drawable_h: u32,
}

pub struct NativeWindow {
    width: u32,
    height: u32,
    host_sized: bool,
    min_size: Option<(u32, u32)>,
    host_scale_override: Option<f64>,
    first_frame_shown: bool,
    cursor: NativeCursor,
    backend: Backend,
    #[cfg(target_os = "linux")]
    at_spi: Option<(Box<dyn crate::AtSpiTransport>, crate::AccessTree)>,
    #[cfg(not(target_arch = "wasm32"))]
    dnd_ctrl: matari_audio_drag_and_drop::Controller,
    dnd_pending: Vec<NativeEvent>,
}

impl fmt::Debug for NativeWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeWindow")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("backend", &self.backend)
            .finish()
    }
}

macro_rules! dispatch {
    ($backend:expr, $h:ident => $headless:expr, $w:ident => $native:expr) => {
        match $backend {
            Backend::Headless($h) => $headless,
            #[cfg(target_os = "linux")]
            Backend::X11($w) => $native,
            #[cfg(target_os = "linux")]
            Backend::Wayland($w) => $native,
            #[cfg(target_os = "windows")]
            Backend::Win32($w) => $native,
            #[cfg(target_os = "macos")]
            Backend::AppKit($w) => $native,
        }
    };
}

/// Typed outcome of a native OS clipboard read, distinguishing normal empty/non-text
/// clipboards (`Ready(None)`) from OS, protocol, timeout, or worker errors (`Failed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardReadResult {
    /// Read completed cleanly (`Some(text)` or normal empty/non-text clipboard `None`).
    Ready(Option<String>),
    /// OS clipboard read failed (connection/pipe error, timeout, or worker abort).
    Failed,
}

enum ClipboardRead {
    Ready(Option<String>),
    #[cfg(target_os = "linux")]
    Failed,
    #[cfg(target_os = "linux")]
    Remote(Box<dyn FnOnce() -> ClipboardReadResult + Send>),
}
/// Local text is ready immediately. A pending job wakes the owning window.
#[derive(Debug)]
pub enum ClipboardResponse {
    Ready(Option<String>),
    Pending(ClipboardJob),
    /// Synchronous OS clipboard read or async worker startup failed.
    Failed,
}

/// Non-blocking poll result for an asynchronous [`ClipboardJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPoll {
    /// Worker has not completed yet.
    Pending,
    /// Worker completed cleanly (`Some(text)` or normal empty/non-text `None`).
    Ready(Option<String>),
    /// OS clipboard read failed (native error, timeout, or worker disconnected).
    Failed,
}

#[derive(Debug)]
enum ClipboardJobReceiver {
    Typed(std::sync::mpsc::Receiver<ClipboardReadResult>),
    Legacy(std::sync::mpsc::Receiver<Option<String>>),
}

/// A clipboard response. Poll after wake. Dropping joins any outstanding
/// worker so no thread can run plugin code after unload.
#[derive(Debug)]
pub struct ClipboardJob {
    result: ClipboardJobReceiver,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl ClipboardJob {
    /// Creates a pending clipboard job backed by a typed [`ClipboardReadResult`] channel.
    #[must_use]
    pub fn from_result_receiver(result: std::sync::mpsc::Receiver<ClipboardReadResult>) -> Self {
        Self {
            result: ClipboardJobReceiver::Typed(result),
            worker: None,
        }
    }

    /// Wraps a typed clipboard result receiver alongside a worker thread handle (used by
    /// integration tests to verify non-blocking eviction of stalled clipboard workers).
    #[doc(hidden)]
    #[must_use]
    pub fn from_result_receiver_with_worker(
        result: std::sync::mpsc::Receiver<ClipboardReadResult>,
        worker: std::thread::JoinHandle<()>,
    ) -> Self {
        Self {
            result: ClipboardJobReceiver::Typed(result),
            worker: Some(worker),
        }
    }

    /// Creates a pending clipboard job backed by a caller-supplied `Option<String>` channel
    /// (for deterministic async tests; channel disconnect surfaces as [`ClipboardPoll::Failed`]).
    #[must_use]
    pub fn from_receiver(result: std::sync::mpsc::Receiver<Option<String>>) -> Self {
        Self {
            result: ClipboardJobReceiver::Legacy(result),
            worker: None,
        }
    }

    /// Polls this clipboard job without blocking, distinguishing normal empty completion
    /// (`Ready(None)`) from typed OS/worker read failures (`Failed`).
    #[must_use]
    pub fn try_poll(&self) -> ClipboardPoll {
        match &self.result {
            ClipboardJobReceiver::Typed(rx) => match rx.try_recv() {
                Ok(ClipboardReadResult::Ready(text)) => ClipboardPoll::Ready(text),
                Ok(ClipboardReadResult::Failed) => ClipboardPoll::Failed,
                Err(std::sync::mpsc::TryRecvError::Empty) => ClipboardPoll::Pending,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => ClipboardPoll::Failed,
            },
            ClipboardJobReceiver::Legacy(rx) => match rx.try_recv() {
                Ok(text) => ClipboardPoll::Ready(text),
                Err(std::sync::mpsc::TryRecvError::Empty) => ClipboardPoll::Pending,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => ClipboardPoll::Failed,
            },
        }
    }

    pub fn try_result(&self) -> Option<Option<String>> {
        match self.try_poll() {
            ClipboardPoll::Pending => None,
            ClipboardPoll::Ready(text) => Some(text),
            ClipboardPoll::Failed => Some(None),
        }
    }
}
impl Drop for ClipboardJob {
    fn drop(&mut self) {
        // CRITICAL: never synchronously `.join()` a stalled or evicted clipboard worker on the
        // UI thread. Only join when the worker has already finished (zero-wait cleanup); otherwise
        // drop the JoinHandle so the OS thread detaches cleanly without blocking UI ticks.
        if let Some(worker) = self.worker.take()
            && worker.is_finished()
        {
            let _ = worker.join();
        }
    }
}

enum ClipboardImageRead {
    Ready(morf_core::ClipboardImageOutcome),
    #[cfg(target_os = "linux")]
    Remote(Box<dyn FnOnce(Arc<AtomicBool>) -> morf_core::ClipboardImageOutcome + Send>),
}

/// Immediate or asynchronous response to an explicit [`NativeWindow::request_clipboard_image`] call.
#[derive(Debug)]
pub enum ClipboardImageResponse {
    /// Image read completed synchronously on the calling thread.
    Ready(morf_core::ClipboardImageOutcome),
    /// Remote selection transfer is in flight; poll after wake.
    Pending(ClipboardImageJob),
}

/// Non-blocking poll result for an asynchronous [`ClipboardImageJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardImagePoll {
    /// Worker has not completed yet.
    Pending,
    /// Worker completed with a typed [`morf_core::ClipboardImageOutcome`].
    Ready(morf_core::ClipboardImageOutcome),
}

/// An in-flight asynchronous OS clipboard image read. Poll after wake, cancel on focus/close.
///
/// Dropping cancels the worker and only joins if it has already finished so stalled remote
/// selection owners can never block the UI thread.
#[derive(Debug)]
pub struct ClipboardImageJob {
    result: std::sync::mpsc::Receiver<morf_core::ClipboardImageOutcome>,
    cancel: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ClipboardImageJob {
    /// Creates a pending clipboard image job backed by a caller-supplied channel (for deterministic
    /// headless and integration tests).
    #[must_use]
    pub fn from_receiver(
        result: std::sync::mpsc::Receiver<morf_core::ClipboardImageOutcome>,
    ) -> Self {
        Self {
            result,
            cancel: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }

    /// Signals the background worker (if any) to abort promptly on staleness or cancellation.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Polls this clipboard image job without blocking.
    #[must_use]
    pub fn try_poll(&self) -> ClipboardImagePoll {
        match self.result.try_recv() {
            Ok(outcome) => ClipboardImagePoll::Ready(outcome),
            Err(std::sync::mpsc::TryRecvError::Empty) => ClipboardImagePoll::Pending,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                ClipboardImagePoll::Ready(morf_core::ClipboardImageOutcome::Failed(
                    "clipboard image worker disconnected".into(),
                ))
            }
        }
    }
}

impl Drop for ClipboardImageJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take()
            && worker.is_finished()
        {
            let _ = worker.join();
        }
    }
}

impl NativeWindow {
    fn wrap(width: u32, height: u32, backend: Backend) -> Self {
        Self {
            width,
            height,
            host_sized: false,
            min_size: None,
            host_scale_override: None,
            first_frame_shown: false,
            cursor: NativeCursor::Default,
            backend,
            #[cfg(target_os = "linux")]
            at_spi: None,
            #[cfg(not(target_arch = "wasm32"))]
            dnd_ctrl: matari_audio_drag_and_drop::Controller::new(),
            dnd_pending: Vec::new(),
        }
    }

    pub fn open(
        parent: ParentWindow,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        Self::open_with_options(parent, width, height, title, WindowOpenOptions::default())
    }

    pub fn open_with_options(
        parent: ParentWindow,
        width: u32,
        height: u32,
        title: &str,
        options: WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        #[cfg(target_os = "linux")]
        if let ParentWindow::WaylandNested { socket, token } = parent {
            return Self::open_nested_token(
                Self::adopt_nested_fd(socket),
                token,
                width,
                height,
                title,
            );
        }
        if width == 0 || height == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        let (width, height, backend) = match parent {
            ParentWindow::Headless => {
                let (dw, dh, dock_clamped, dock_reserved, dock_wa) = if let Some(opts) =
                    options.dock
                {
                    let mut clamped =
                        crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output);
                    clamped.namespace = opts.namespace;
                    let wa = (
                        0,
                        0,
                        crate::FALLBACK_WORK_AREA.0,
                        crate::FALLBACK_WORK_AREA.1,
                    );
                    let (dw, dh) = dock::headless_dock_size(clamped.edge, clamped.thickness_px, wa);
                    (dw, dh, Some(clamped), true, wa)
                } else {
                    (
                        width,
                        height,
                        None,
                        false,
                        (
                            0,
                            0,
                            crate::FALLBACK_WORK_AREA.0,
                            crate::FALLBACK_WORK_AREA.1,
                        ),
                    )
                };
                let caps = crate::WindowCaps {
                    windows: true,
                    transient: true,
                    positioning: true,
                    backdrop: crate::Backdrop::Frosted,
                };
                let mut st = HeadlessState::new(
                    dw,
                    dh,
                    title,
                    crate::Backdrop::grant(options.backdrop, caps),
                    true,
                    None,
                    caps,
                );
                (st.dock, st.dock_reserved, st.dock_work_area) =
                    (dock_clamped, dock_reserved, dock_wa);
                (dw, dh, Backend::Headless(Box::new(st)))
            }
            #[cfg(target_os = "linux")]
            ParentWindow::X11(xid) => {
                let mut win = x11::X11Window::open_with_options(xid, width, height, &options)?;
                if xid == 0 {
                    win.set_title(title);
                }
                let (iw, ih) = win.initial_size();
                (iw, ih, Backend::X11(win))
            }
            #[cfg(target_os = "linux")]
            ParentWindow::Wayland(surf) => {
                let win = wayland::WaylandWindow::open_with_options(
                    None, surf, width, height, title, &options,
                )?;
                let (iw, ih) = win.initial_size();
                (iw, ih, Backend::Wayland(win))
            }
            #[cfg(target_os = "linux")]
            ParentWindow::WaylandOnDisplay { display, surface } => {
                let win = wayland::WaylandWindow::open_with_options(
                    Some(display),
                    surface,
                    width,
                    height,
                    title,
                    &options,
                )?;
                let (iw, ih) = win.initial_size();
                (iw, ih, Backend::Wayland(win))
            }
            #[cfg(target_os = "windows")]
            ParentWindow::Win32(hwnd) => {
                let win =
                    win32::Win32Window::open_with_options(hwnd, width, height, title, &options)?;
                let (iw, ih) = win.initial_size();
                (iw.max(1), ih.max(1), Backend::Win32(win))
            }
            #[cfg(target_os = "macos")]
            ParentWindow::AppKit(view) => {
                let win =
                    macos::AppKitWindow::open_with_options(view, width, height, title, &options)?;
                let (iw, ih) = win.initial_size();
                (iw.max(1), ih.max(1), Backend::AppKit(win))
            }
            _ => return Err(WindowError::LibraryUnavailable("unsupported_parent_for_os")),
        };
        Ok(Self::wrap(width, height, backend))
    }

    /// Opens a CLAP nested Wayland embedded window (`clap_surface_embedding_v1`), taking ownership of `socket`.
    #[allow(unused_variables)]
    pub fn open_wayland_nested(
        socket: i32,
        token: &str,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        #[cfg(target_os = "linux")]
        {
            Self::open_wayland_nested_fd(Self::adopt_nested_fd(socket), token, width, height, title)
        }
        #[cfg(not(target_os = "linux"))]
        {
            if width == 0 || height == 0 {
                return Err(WindowError::InvalidDimensions);
            }
            Err(WindowError::LibraryUnavailable("wayland_nested"))
        }
    }

    /// Consume the socket exactly once, including on validation failure.
    #[cfg(target_os = "linux")]
    pub fn open_wayland_owned(
        socket: std::os::fd::OwnedFd,
        token: &str,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        Self::open_wayland_nested_fd(Some(socket), token, width, height, title)
    }

    #[cfg(target_os = "linux")]
    fn adopt_nested_fd(socket: i32) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        // SAFETY: caller transferred ownership of a valid open fd (negative means invalid).
        (socket >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(socket) })
    }

    #[cfg(target_os = "linux")]
    fn open_wayland_nested_fd(
        socket: Option<std::os::fd::OwnedFd>,
        token: &str,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        if width == 0 || height == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        Ok(Self::wrap(
            width,
            height,
            Backend::Wayland(wayland::WaylandWindow::open_nested(
                socket, token, width, height, title,
            )?),
        ))
    }

    #[cfg(target_os = "linux")]
    fn open_nested_token(
        socket: Option<std::os::fd::OwnedFd>,
        token: usize,
        width: u32,
        height: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        if width == 0 || height == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        let tok = (token != 0)
            .then(|| unsafe { std::ffi::CStr::from_ptr(token as *const std::ffi::c_char) })
            .and_then(|c| c.to_str().ok());
        if let Some(tok) = tok {
            return Self::open_wayland_nested_fd(socket, tok, width, height, title);
        }
        Err(WindowError::WindowCreateFailed)
    }

    /// Probes what plugin top-level windows and backdrops the platform grants under this editor window.
    #[must_use]
    pub fn window_caps(&self) -> crate::WindowCaps {
        dispatch!(&self.backend, h => h.caps, w => w.window_caps())
    }

    /// Configures synthetic [`crate::WindowCaps`] on a headless window for tests.
    #[allow(irrefutable_let_patterns)]
    pub fn set_window_caps(&mut self, caps: crate::WindowCaps) {
        if let Backend::Headless(h) = &mut self.backend {
            h.caps = caps;
            h.backdrop = crate::Backdrop::grant(h.backdrop, caps);
        }
    }

    /// Opens a plugin-owned top-level window parented to `self`, returning the window and granted [`crate::Backdrop`].
    #[allow(unused_variables)]
    pub fn open_top_level(
        &self,
        req: &crate::WindowRequest,
        intent: &crate::UserIntent,
    ) -> Result<(Self, crate::Backdrop), WindowError> {
        if req.size.0 == 0 || req.size.1 == 0 {
            return Err(WindowError::InvalidDimensions);
        }
        match &self.backend {
            Backend::Headless(h) => {
                if !h.caps.windows {
                    return Err(WindowError::WindowCreateFailed);
                }
                let granted = crate::Backdrop::grant(req.backdrop, h.caps);
                let s = h.scale.effective();
                let (pw, ph) = crate::floating::physical_size(req.popup_size(h.work_area), s);
                let mut child =
                    HeadlessState::new(pw, ph, &req.title, granted, req.focus, h.work_area, h.caps);
                child.scale = ScaleState::new(s);
                Ok((
                    Self::wrap(pw, ph, Backend::Headless(Box::new(child))),
                    granted,
                ))
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => {
                let (c, b) = w.open_top_level(req, intent)?;
                let (cw, ch) = c.initial_size();
                Ok((Self::wrap(cw, ch, Backend::X11(c)), b))
            }
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => {
                let (c, b) = w.open_top_level(req, intent)?;
                let (cw, ch) = c.initial_size();
                Ok((Self::wrap(cw, ch, Backend::Wayland(c)), b))
            }
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => {
                let (c, b) = w.open_top_level(req)?;
                let (cw, ch) = c.initial_size();
                Ok((Self::wrap(cw, ch, Backend::Win32(c)), b))
            }
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => {
                let (c, b) = w.open_top_level(req)?;
                let (cw, ch) = c.initial_size();
                Ok((Self::wrap(cw, ch, Backend::AppKit(c)), b))
            }
        }
    }

    /// Logical monitor work area `(x, y, w, h)` for `scale`, or `None` when unknown.
    #[allow(unused_variables)]
    #[must_use]
    pub fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
        match &self.backend {
            Backend::Headless(h) => h.work_area,
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.work_area_for_scale(scale),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.work_area(),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.work_area_for_scale(scale),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.work_area(),
        }
    }

    /// Logical monitor work area `(x, y, w, h)` at this window's own scale.
    #[must_use]
    pub fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
        self.work_area_for_scale(self.scale_factor())
    }

    /// Configures a synthetic logical work area on a headless window for tests.
    #[allow(irrefutable_let_patterns)]
    pub fn set_work_area(&mut self, area: Option<(i32, i32, u32, u32)>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.work_area = area;
            if let (Some(wa), Some(opts)) = (area, &h.dock) {
                h.dock_work_area = wa;
                let (dw, dh) = dock::headless_dock_size(opts.edge, opts.thickness_px, wa);
                (self.width, self.height) = (dw, dh);
                h.pixels.resize(
                    (dw as usize).saturating_mul(dh as usize).saturating_mul(4),
                    0,
                );
            }
        }
    }

    /// Live-updates docked strip thickness (clamped to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`).
    pub fn set_dock_thickness(&mut self, thickness_px: u32) {
        let clamped = dock::clamp_dock_thickness(thickness_px);
        let resized = dispatch!(
            &mut self.backend,
            h => h.dock.as_mut().map(|opts| {
                opts.thickness_px = clamped;
                let wa = h.work_area.unwrap_or(h.dock_work_area);
                let (dw, dh) = dock::headless_dock_size(opts.edge, clamped, wa);
                h.pixels.resize(
                    (dw as usize).saturating_mul(dh as usize).saturating_mul(4),
                    0,
                );
                h.queue.push(NativeEvent::Resize(dw, dh));
                h.wake.store(true, Ordering::Release);
                (dw, dh)
            }),
            w => w.set_dock_thickness(clamped)
        );
        if let Some((nw, nh)) = resized {
            (self.width, self.height) = (nw, nh);
        }
    }

    /// True when native OS desktop edge reservation succeeded.
    #[must_use]
    pub fn is_dock_reserved(&self) -> bool {
        dispatch!(&self.backend, h => h.dock_reserved, w => w.is_dock_reserved())
    }

    /// Returns the docked desktop edge if this window was opened with [`WindowOpenOptions::dock`].
    #[must_use]
    pub fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        dispatch!(&self.backend, h => h.dock.as_ref().map(|d| d.edge), w => w.dock_edge())
    }

    /// Returns the [`crate::Backdrop`] granted by the platform for this window.
    #[must_use]
    pub fn granted_backdrop(&self) -> crate::Backdrop {
        dispatch!(&self.backend, h => h.backdrop, w => w.granted_backdrop())
    }

    /// Live-updates the window backdrop (clamped to platform capabilities) and returns the granted level.
    pub fn set_backdrop(&mut self, backdrop: crate::Backdrop) -> crate::Backdrop {
        dispatch!(
            &mut self.backend,
            h => {
                h.backdrop = crate::Backdrop::grant(backdrop, h.caps);
                h.backdrop
            },
            w => w.set_backdrop(backdrop)
        )
    }

    /// Synchronizes internal surface geometry with a compositor-configured physical size without sending a resize request back to the OS.
    pub fn sync_configured_size(&mut self, width: u32, height: u32) {
        let (w, h) = (width.max(1), height.max(1));
        (self.width, self.height) = (w, h);
        dispatch!(
            &mut self.backend,
            st => st
                .pixels
                .resize((w as usize).saturating_mul(h as usize).saturating_mul(4), 0),
            win => win.sync_configured_size(w, h)
        );
    }

    /// Underlying OS event fd for host-driven event loops (Wayland / X11 on Linux).
    #[allow(unreachable_patterns)]
    #[must_use]
    pub fn event_fd(&self) -> Option<i32> {
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::Headless(h) => h.event_fd_override,
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.event_fd(),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.event_fd(),
            _ => None,
        }
    }

    /// Overrides the raw Linux event fd exposed by a headless window (for deterministic embedded
    /// `EventFdMux` integration tests).
    #[cfg(target_os = "linux")]
    pub fn set_headless_event_fd(&mut self, fd: Option<i32>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.event_fd_override = fd;
        }
    }

    /// Whether the event loop must also watch its fd for Wayland write readiness.
    #[must_use]
    pub fn wants_write(&self) -> bool {
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.wants_write(),
            _ => false,
        }
    }

    #[allow(unused_variables)]
    pub fn set_wayland_sync(&mut self, sync: bool) {
        #[cfg(target_os = "linux")]
        if let Backend::Wayland(w) = &mut self.backend {
            w.set_sync(sync);
        }
    }

    #[allow(unused_variables)]
    pub fn set_wayland_transient(&mut self, handle: &str) -> bool {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.set_transient(handle),
            _ => false,
        }
    }

    #[allow(unused_variables)]
    pub fn set_wayland_activation_token(&mut self, token: &str) -> bool {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.set_activation_token(token),
            _ => false,
        }
    }

    pub fn set_title(&mut self, title: &str) {
        dispatch!(&mut self.backend, h => h.title = title.to_owned(), w => w.set_title(title));
    }

    pub fn set_visible(&mut self, visible: bool) {
        dispatch!(&mut self.backend, h => h.visible = visible, w => w.set_visible(visible));
    }

    #[allow(unused_variables)]
    pub fn focus(&mut self, intent: &crate::UserIntent) -> bool {
        match &mut self.backend {
            Backend::Headless(h) => {
                h.focused = true;
                h.last_stamp = (intent.serial(), intent.time_ms());
                true
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.focus(intent),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.activate_with(std::ptr::null_mut(), None, intent),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.focus(),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.focus(),
        }
    }

    /// Last native input `(serial, time_ms)` captured on pointer press/release or key down.
    #[must_use]
    pub fn last_input_stamp(&self) -> (u32, u32) {
        dispatch!(&self.backend, h => h.last_stamp, w => w.last_input_stamp())
    }

    /// Flushes pending outbound OS display requests (e.g. X11 `XFlush` / Wayland
    /// `wl_display_flush`) and reports whether this window already has buffered or queued events
    /// waiting for [`Self::poll_events`].
    ///
    /// Callers waiting on multiple windows' raw `event_fd()`s should check this before sleeping
    /// in `poll()` so events already drained into a userspace display queue (such as Xlib's
    /// `XPending(dpy) > 0` after a round-trip) do not sleep until timeout.
    pub fn has_pending_events(&mut self) -> bool {
        if !self.dnd_pending.is_empty() {
            return true;
        }
        match &mut self.backend {
            Backend::Headless(h) => !h.queue.is_empty(),
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.has_pending_events(),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.has_pending_events(),
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => false,
            #[cfg(target_os = "macos")]
            Backend::AppKit(_) => false,
        }
    }

    /// Waits on `self`'s event source plus any additional plugin windows' fds under one OS sleep.
    pub fn wait_many_timeout(&mut self, extra_fds: &[i32], timeout_ms: Option<u32>) -> bool {
        self.wait_many_timeout_detailed(extra_fds, timeout_ms)
            .woke()
    }

    /// Like [`Self::wait_many_timeout`], distinguishing whether timeout expired, only the primary
    /// window woke, or one or more extra (child/popup) event sources became ready.
    #[allow(unused_variables)]
    pub fn wait_many_timeout_detailed(
        &mut self,
        extra_fds: &[i32],
        timeout_ms: Option<u32>,
    ) -> WaitWake {
        if !self.dnd_pending.is_empty() {
            return WaitWake::Primary;
        }
        #[cfg(target_os = "windows")]
        if let Backend::Win32(w) = &mut self.backend {
            return w.wait_many_timeout_detailed(timeout_ms);
        }
        if extra_fds.is_empty() {
            return if self.wait_events_timeout(timeout_ms) {
                WaitWake::Primary
            } else {
                WaitWake::Timeout
            };
        }
        match &mut self.backend {
            Backend::Headless(h) => {
                if !h.queue.is_empty() || h.wake.swap(false, Ordering::AcqRel) {
                    return WaitWake::Primary;
                }
                #[cfg(target_os = "linux")]
                {
                    let slice = timeout_ms.map(|m| m.min(2)).or(Some(2));
                    if linux_sys::poll_extra_fds(extra_fds, slice) {
                        return WaitWake::Extra;
                    }
                    if !h.queue.is_empty() || h.wake.swap(false, Ordering::AcqRel) {
                        WaitWake::Primary
                    } else {
                        WaitWake::Timeout
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    if self.wait_events_timeout(timeout_ms) {
                        WaitWake::Primary
                    } else {
                        WaitWake::Timeout
                    }
                }
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.wait_many_timeout_detailed(extra_fds, timeout_ms),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.wait_many_timeout_detailed(extra_fds, timeout_ms),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.wait_many_timeout_detailed(timeout_ms),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => {
                if w.wait_events_timeout(timeout_ms) {
                    WaitWake::Primary
                } else {
                    WaitWake::Timeout
                }
            }
        }
    }

    #[allow(unreachable_patterns)]
    fn headless(&self) -> Option<&HeadlessState> {
        match &self.backend {
            Backend::Headless(h) => Some(h),
            _ => None,
        }
    }

    #[must_use]
    pub fn headless_title(&self) -> Option<&str> {
        Some(&self.headless()?.title)
    }
    #[must_use]
    pub fn headless_visible(&self) -> Option<bool> {
        Some(self.headless()?.visible)
    }
    #[must_use]
    pub fn headless_backdrop(&self) -> Option<crate::Backdrop> {
        Some(self.headless()?.backdrop)
    }
    #[must_use]
    pub fn headless_focused(&self) -> Option<bool> {
        Some(self.headless()?.focused)
    }

    pub fn wake_handle(&self) -> WakeHandle {
        match &self.backend {
            Backend::Headless(h) => WakeHandle(WakeInner::Headless(Arc::clone(&h.wake))),
            #[cfg(target_os = "linux")]
            Backend::X11(w) => WakeHandle(WakeInner::EventFd(w.wake_fd())),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => WakeHandle(WakeInner::EventFd(w.wake_fd())),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => WakeHandle(WakeInner::Win32(w.wake())),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => WakeHandle(WakeInner::AppKit(w.wake())),
        }
    }

    /// Attaches an optional [`MainThreadWaker`] notified whenever the native window enqueues an
    /// input, resize, DPI, IME, drag-and-drop, or close event (enabling true 0 Hz [`MainThreadPump`]
    /// sleep on macOS).
    #[allow(unused_variables)]
    pub fn set_main_thread_waker(&mut self, waker: Option<MainThreadWaker>) {
        #[cfg(target_os = "macos")]
        if let Backend::AppKit(w) = &mut self.backend {
            w.set_event_waker(waker);
        }
    }

    /// Attaches an optional UI-thread wake callback invoked asynchronously whenever this native
    /// window receives OS events (used on embedded Win32 hosts so owned child/popup windows pump
    /// reliably even when the DAW host pauses or throttles `on_timer`; Linux uses `raw_event_fd`
    /// and macOS uses `set_main_thread_waker`).
    #[allow(unused_variables)]
    pub fn set_embedded_wake_callback(
        &mut self,
        callback: Option<Arc<dyn Fn() -> EmbeddedWakeOutcome + Send + Sync>>,
    ) {
        let wrapped = callback.map(EmbeddedWakeCallback::new);
        if let Backend::Headless(h) = &mut self.backend {
            h.embedded_wake = wrapped;
            if h.embedded_wake.is_none() {
                h.embedded_wake_active = false;
                h.embedded_wake_delay = None;
            }
        } else {
            #[cfg(target_os = "windows")]
            if let Backend::Win32(w) = &mut self.backend {
                w.set_embedded_wake_callback(wrapped);
            }
        }
    }

    /// Updates whether an embedded child window's on-demand animation timer should be armed (`true`)
    /// or disarmed (`false`, 0 Hz idle; Win32/Headless counterpart to Linux `raw_event_fd` and
    /// macOS `MainThreadPump`).
    #[allow(unused_variables)]
    pub fn set_embedded_wake_active(&mut self, active: bool) {
        self.set_embedded_wake_delay(active.then_some(std::time::Duration::from_millis(16)));
    }

    /// Arms (`Some(delay)`) or disarms (`None`, 0 Hz idle) an embedded window's on-demand wake
    /// timer with a specific target delay (allowing occluded/hidden backoff intervals without
    /// spinning at full refresh rate).
    #[allow(unused_variables)]
    pub fn set_embedded_wake_delay(&mut self, delay: Option<std::time::Duration>) {
        if let Backend::Headless(h) = &mut self.backend {
            if h.embedded_wake.is_some() {
                h.embedded_wake_active = delay.is_some();
                h.embedded_wake_delay = delay;
            } else {
                h.embedded_wake_active = false;
                h.embedded_wake_delay = None;
            }
        } else {
            #[cfg(target_os = "windows")]
            if let Backend::Win32(w) = &mut self.backend {
                w.set_embedded_wake_delay(delay);
            }
        }
    }

    /// Invokes a headless window's attached embedded wake callback (for testing embedded popup
    /// wake paths without an OS message loop).
    #[must_use]
    pub fn trigger_headless_embedded_wake(&mut self) -> Option<EmbeddedWakeOutcome> {
        let cb = match &self.backend {
            Backend::Headless(h) => h.embedded_wake.clone()?,
            _ => return None,
        };
        let outcome = cb.invoke();
        if let Backend::Headless(h) = &mut self.backend {
            h.embedded_wake_delay = PumpDeadline(h.embedded_wake_delay).after_work(outcome).0;
            h.embedded_wake_active = h.embedded_wake_delay.is_some();
        }
        Some(outcome)
    }

    /// Returns whether a headless window currently has an armed embedded wake timer.
    #[must_use]
    pub fn headless_embedded_wake_active(&self) -> Option<bool> {
        Some(self.headless()?.embedded_wake_active)
    }

    /// Returns a headless window's currently armed embedded wake delay (`None` on native backends).
    #[must_use]
    pub fn headless_embedded_wake_delay(&self) -> Option<Option<std::time::Duration>> {
        Some(self.headless()?.embedded_wake_delay)
    }

    /// True when the last CPU `present_rgba8` call deferred committing a buffer (for example due
    /// to Wayland SHM slot backpressure or an unconfigured surface), so the requested frame size
    /// has not yet been presented to the compositor.
    #[must_use]
    pub fn cpu_present_deferred(&self) -> bool {
        match &self.backend {
            Backend::Headless(h) => h.cpu_present_deferred || !h.surface_ready,
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.cpu_present_deferred(),
            #[cfg(target_os = "linux")]
            Backend::X11(_) => false,
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => false,
            #[cfg(target_os = "macos")]
            Backend::AppKit(_) => false,
        }
    }

    /// Configures whether a headless test window simulates CPU present backpressure deferral.
    pub fn set_headless_cpu_present_deferred(&mut self, deferred: bool) {
        if let Backend::Headless(h) = &mut self.backend {
            h.cpu_present_deferred = deferred;
        }
    }

    /// Configures whether a headless test window simulates a failing CPU present.
    pub fn set_headless_present_error(&mut self, fail: bool) {
        if let Backend::Headless(h) = &mut self.backend {
            h.present_error = fail;
        }
    }

    /// Ensures an outer standalone Wayland `xdg_toplevel` host surface (which embeds a child
    /// `wl_subsurface` editor) has a valid `wl_shm` backing buffer attached and committed after
    /// `xdg_surface::configure` and on resize so strict compositors (e.g. KWin) map the window.
    /// No-op on non-Wayland backends or embedded surfaces.
    pub fn ensure_standalone_host_surface_mapped(&mut self) -> bool {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => {
                let (lw, lh) = w.content_logical_size();
                w.commit_standalone_host_surface(lw, lh)
            }
            _ => false,
        }
    }

    /// Flushes any staged OS surface state right before a GPU frame submission so the compositor
    /// applies the state atomically with the GPU swapchain's buffer commit.
    #[allow(unused_variables)]
    pub fn prepare_gpu_present(&mut self, phys_w: u32, phys_h: u32) {
        match &mut self.backend {
            Backend::Headless(h) => {
                h.last_gpu_prepare_size = Some((phys_w, phys_h));
            }
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.prepare_gpu_present(phys_w, phys_h),
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.prepare_gpu_present(phys_w, phys_h),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.prepare_gpu_present(phys_w, phys_h),
            #[cfg(target_os = "macos")]
            Backend::AppKit(_) => {}
        }
    }

    /// Sets the native window's opaque fallback background color (sRGB 8-bit RGBA) used when an
    /// opaque window exposes newly resized pixels before the next frame presents.
    #[allow(unused_variables)]
    pub fn set_background_color(&mut self, rgba: [u8; 4]) {
        match &mut self.backend {
            Backend::Headless(h) => {
                h.bg_color = Some(rgba);
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.set_background_color(rgba),
            #[cfg(target_os = "linux")]
            Backend::Wayland(_) => {}
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.set_background_color(rgba),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.set_background_color(rgba),
        }
    }

    /// Returns the headless test window's cached background color (`None` on native backends).
    #[must_use]
    pub fn headless_background_color(&self) -> Option<[u8; 4]> {
        self.headless()?.bg_color
    }

    /// Notifies the native window backend that the editor has presented at least one visible
    /// (`Shown` GPU or non-deferred CPU) frame.
    ///
    /// On macOS this arms occlusion-based `MainThreadPump` pausing only *after* a visible frame
    /// has landed, preventing ViewBridge / host windows that transiently report `occlusionState == 0`
    /// on open from freezing before the first frame appears.
    pub fn mark_first_frame_shown(&mut self) {
        match &mut self.backend {
            Backend::Headless(h) => {
                self.first_frame_shown = true;
                h.first_frame_shown = true;
            }
            #[cfg(target_os = "linux")]
            Backend::X11(_) => self.first_frame_shown = true,
            #[cfg(target_os = "linux")]
            Backend::Wayland(_) => self.first_frame_shown = true,
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => self.first_frame_shown = true,
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => {
                self.first_frame_shown = true;
                w.mark_first_frame_shown();
            }
        }
    }

    /// Returns whether [`Self::mark_first_frame_shown`] has been called on this window.
    #[must_use]
    pub const fn first_frame_shown(&self) -> bool {
        self.first_frame_shown
    }

    /// Returns whether [`Self::mark_first_frame_shown`] has been called on a headless test window.
    #[must_use]
    pub fn headless_first_frame_shown(&self) -> Option<bool> {
        Some(self.headless()?.first_frame_shown)
    }

    /// Overrides the visibility snapshot returned by [`Self::surface_visibility_snapshot`] on a
    /// headless test window.
    pub fn set_headless_visibility_snapshot(&mut self, snapshot: Option<WindowVisibilitySnapshot>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.visibility_snapshot = snapshot;
        }
    }

    /// Returns a point-in-time visibility/geometry snapshot of the native window/view, if supported.
    ///
    /// `view_w`/`view_h`/`layer_w`/`layer_h` are normalized to **logical points** across all
    /// backends (matching `NSView.bounds` on macOS), while `drawable_w`/`drawable_h` hold
    /// **physical pixels**.
    #[must_use]
    pub fn surface_visibility_snapshot(&self) -> Option<WindowVisibilitySnapshot> {
        let default_snapshot =
            |view_hidden: bool, has_window: bool, occlusion_bits: u64, scale: f64| {
                let safe_scale = if scale.is_finite() && scale > 0.0 {
                    scale
                } else {
                    1.0
                };
                let to_logical = |phys: u32| -> u32 {
                    if phys == 0 {
                        0
                    } else {
                        ((f64::from(phys) / safe_scale).round().max(1.0)) as u32
                    }
                };
                let (logical_w, logical_h) = (to_logical(self.width), to_logical(self.height));
                WindowVisibilitySnapshot {
                    view_hidden,
                    has_window,
                    occlusion_bits,
                    view_w: logical_w,
                    view_h: logical_h,
                    layer_w: logical_w,
                    layer_h: logical_h,
                    drawable_w: self.width,
                    drawable_h: self.height,
                }
            };
        match &self.backend {
            Backend::Headless(h) => h.visibility_snapshot.or_else(|| {
                let hidden = !h.visible;
                Some(default_snapshot(
                    hidden,
                    true,
                    if hidden { 0 } else { 1 << 1 },
                    h.scale.effective(),
                ))
            }),
            #[cfg(target_os = "linux")]
            Backend::X11(w) => {
                let (view_hidden, has_window, occlusion_bits) = w.visibility_state();
                Some(default_snapshot(
                    view_hidden,
                    has_window,
                    occlusion_bits,
                    w.scale_factor(),
                ))
            }
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => {
                let hidden = !w.surface_ready();
                Some(default_snapshot(
                    hidden,
                    true,
                    if hidden { 0 } else { 1 << 1 },
                    w.scale_factor(),
                ))
            }
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => {
                let hidden = !w.surface_ready();
                Some(default_snapshot(
                    hidden,
                    true,
                    if hidden { 0 } else { 1 << 1 },
                    w.scale_factor(),
                ))
            }
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.surface_visibility_snapshot(),
        }
    }

    /// Returns the last physical size passed to [`Self::prepare_gpu_present`] on a headless window.
    #[must_use]
    pub fn headless_last_gpu_prepare_size(&self) -> Option<(u32, u32)> {
        self.headless()?.last_gpu_prepare_size
    }

    pub fn scale_factor(&self) -> f64 {
        dispatch!(&self.backend, h => h.scale.effective(), w => w.scale_factor())
    }

    pub fn set_scale(&mut self, scale: f64) {
        dispatch!(
            &mut self.backend,
            h => {
                if scale.is_finite() && scale > 0.0 {
                    h.scale.set_manual_scale(scale);
                }
            },
            w => w.set_scale(scale)
        );
    }

    /// Returns the explicit host DPI scale override, if any (`Some(1.0)` is distinct from `None`).
    #[must_use]
    pub const fn host_scale_override(&self) -> Option<f64> {
        self.host_scale_override
    }

    /// Sets or clears an explicit host DPI scale override so OS DPI notifications (`WM_DPICHANGED`,
    /// `Xft.dpi`) cannot clobber a host-mandated scale (including `Some(1.0)`).
    pub fn set_host_scale_override(&mut self, scale: Option<f64>) {
        let clamped = scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(0.25, 8.0));
        self.host_scale_override = clamped;
        dispatch!(&mut self.backend, h => { h.scale.set_host_override(clamped); }, w => w.set_host_scale_override(clamped));
    }

    fn clipboard_read(&self) -> ClipboardRead {
        match &self.backend {
            Backend::Headless(h) => ClipboardRead::Ready(h.clipboard.clone()),
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.clipboard_read(),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.clipboard_read(),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => ClipboardRead::Ready(w.clipboard_get()),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => ClipboardRead::Ready(w.clipboard_get()),
        }
    }

    fn clipboard_image_read(&self, max_bytes: usize) -> ClipboardImageRead {
        match &self.backend {
            Backend::Headless(h) => {
                let outcome = match &h.clipboard_image {
                    morf_core::ClipboardImageOutcome::Image(img) if img.byte_len() > max_bytes => {
                        morf_core::ClipboardImageOutcome::Oversized {
                            limit_bytes: max_bytes,
                        }
                    }
                    other => other.clone(),
                };
                ClipboardImageRead::Ready(outcome)
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.clipboard_image_read(max_bytes),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.clipboard_image_read(max_bytes),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => ClipboardImageRead::Ready(w.clipboard_image_get(max_bytes)),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => ClipboardImageRead::Ready(w.clipboard_image_get(max_bytes)),
        }
    }

    /// Sets the synchronous clipboard image returned by [`Self::request_clipboard_image`] on a
    /// headless test window (`None` sets [`morf_core::ClipboardImageOutcome::Empty`]).
    pub fn set_headless_clipboard_image(&mut self, image: Option<morf_core::ClipboardImage>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.clipboard_image = match image {
                Some(img) => morf_core::ClipboardImageOutcome::Image(img),
                None => morf_core::ClipboardImageOutcome::Empty,
            };
        }
    }

    /// Sets an explicit [`morf_core::ClipboardImageOutcome`] returned by
    /// [`Self::request_clipboard_image`] on a headless test window (for testing `Empty`,
    /// `Unsupported`, `Oversized`, `Denied`, `Timeout`, and `Failed` paths deterministically).
    pub fn set_headless_clipboard_image_outcome(
        &mut self,
        outcome: morf_core::ClipboardImageOutcome,
    ) {
        if let Backend::Headless(h) = &mut self.backend {
            h.clipboard_image = outcome;
        }
    }

    /// Scripts a pending asynchronous clipboard image response on a headless test window.
    /// Passing `Some(rx)` appends to the FIFO queue of pending headless jobs; passing `None`
    /// clears all scripted pending clipboard image jobs.
    pub fn set_headless_pending_clipboard_image(
        &mut self,
        rx: Option<std::sync::mpsc::Receiver<morf_core::ClipboardImageOutcome>>,
    ) {
        if let Backend::Headless(h) = &mut self.backend
            && let Ok(mut guard) = h.pending_clipboard_image_rx.lock()
        {
            match rx {
                Some(rx) => guard.push_back(ClipboardImageJob::from_receiver(rx)),
                None => guard.clear(),
            }
        }
    }

    /// Scripts a pending asynchronous clipboard response on a headless test window.
    /// Passing `Some(rx)` appends to the FIFO queue of pending headless clipboard jobs;
    /// passing `None` clears all scripted pending clipboard jobs.
    pub fn set_headless_pending_clipboard(
        &mut self,
        rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    ) {
        if let Backend::Headless(h) = &mut self.backend
            && let Ok(mut guard) = h.pending_clipboard_rx.lock()
        {
            match rx {
                Some(rx) => guard.push_back(ClipboardJob::from_receiver(rx)),
                None => guard.clear(),
            }
        }
    }

    /// Scripts a pending typed [`ClipboardReadResult`] asynchronous clipboard response on a
    /// headless test window (allowing deterministic simulation of `Ready(Some)`, `Ready(None)`,
    /// and native `Failed` outcomes without spawning helper threads).
    pub fn set_headless_pending_clipboard_result(
        &mut self,
        rx: Option<std::sync::mpsc::Receiver<ClipboardReadResult>>,
    ) {
        if let Backend::Headless(h) = &mut self.backend
            && let Ok(mut guard) = h.pending_clipboard_rx.lock()
        {
            match rx {
                Some(rx) => guard.push_back(ClipboardJob::from_result_receiver(rx)),
                None => guard.clear(),
            }
        }
    }

    /// Overrides the observed outcome of [`Self::clipboard_set`] on a headless test window
    /// (`None` restores normal success).
    pub fn set_headless_clipboard_set_result(&mut self, result: Option<bool>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.clipboard_set_override = result;
        }
    }

    /// Overrides the observed outcome of [`Self::request_focus`] on a headless test window
    /// (`None` restores normal immediate acceptance).
    pub fn set_headless_focus_request_result(&mut self, result: Option<bool>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.focus_request_override = result;
        }
    }

    /// Number of positive [`Self::request_focus`]`(true)` calls observed on a headless test window.
    #[must_use]
    pub fn headless_focus_request_count(&self) -> usize {
        self.headless().map_or(0, |h| h.focus_request_count)
    }

    /// Last [`CpuAlphaMode`] passed to [`Self::present_rgba8_with_alpha`] on a headless test window.
    #[must_use]
    pub fn headless_last_alpha_mode(&self) -> Option<CpuAlphaMode> {
        Some(self.headless()?.last_alpha_mode)
    }

    /// Last damage rectangle list applied on a headless test window (`None` when the last present
    /// was a full-frame upload, `Some(rects)` when a partial damage-rect present ran).
    #[must_use]
    pub fn headless_last_present_damage(&self) -> Option<&[[u32; 4]]> {
        self.headless()?.last_present_damage.as_deref()
    }

    /// Overrides the reported display refresh rate (Hz) on a headless test window.
    pub fn set_headless_refresh_hz(&mut self, hz: f64) {
        if let Backend::Headless(h) = &mut self.backend
            && hz.is_finite()
            && hz > 0.0
        {
            h.refresh_hz = hz;
        }
    }

    /// Start a read without waiting for remote selection owners.
    pub fn request_clipboard(&self) -> ClipboardResponse {
        if let Backend::Headless(h) = &self.backend
            && let Ok(mut guard) = h.pending_clipboard_rx.lock()
            && let Some(job) = guard.pop_front()
        {
            return ClipboardResponse::Pending(job);
        }
        match self.clipboard_read() {
            ClipboardRead::Ready(text) => ClipboardResponse::Ready(text),
            #[cfg(target_os = "linux")]
            ClipboardRead::Failed => ClipboardResponse::Failed,
            #[cfg(target_os = "linux")]
            ClipboardRead::Remote(read) => {
                let wake = self.wake_handle();
                let (tx, result) = std::sync::mpsc::channel();
                let Ok(worker) = std::thread::Builder::new()
                    .name("morf-clipboard".into())
                    .spawn(move || {
                        let _ = tx.send(read());
                        wake.wake();
                    })
                else {
                    return ClipboardResponse::Failed;
                };
                ClipboardResponse::Pending(ClipboardJob {
                    result: ClipboardJobReceiver::Typed(result),
                    worker: Some(worker),
                })
            }
        }
    }

    /// Starts an explicit, user-initiated OS clipboard image read using the default
    /// `16 MiB` transfer ceiling ([`morf_core::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES`]).
    #[must_use]
    pub fn request_clipboard_image(&self) -> ClipboardImageResponse {
        self.request_clipboard_image_with_limit(morf_core::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES)
    }

    /// Starts an explicit, user-initiated OS clipboard image read with a custom transfer ceiling
    /// in bytes (`max_bytes`), enforced before copying or allocating unbounded OS buffers.
    #[must_use]
    pub fn request_clipboard_image_with_limit(&self, max_bytes: usize) -> ClipboardImageResponse {
        if let Backend::Headless(h) = &self.backend {
            if let Ok(mut guard) = h.pending_clipboard_image_rx.lock()
                && let Some(job) = guard.pop_front()
            {
                return ClipboardImageResponse::Pending(job);
            }
            return match self.clipboard_image_read(max_bytes) {
                ClipboardImageRead::Ready(outcome) => ClipboardImageResponse::Ready(outcome),
                #[cfg(target_os = "linux")]
                ClipboardImageRead::Remote(_) => {
                    ClipboardImageResponse::Ready(morf_core::ClipboardImageOutcome::Empty)
                }
            };
        }
        if crate::external::denied() {
            return ClipboardImageResponse::Ready(morf_core::ClipboardImageOutcome::Denied);
        }
        match self.clipboard_image_read(max_bytes) {
            ClipboardImageRead::Ready(outcome) => ClipboardImageResponse::Ready(outcome),
            #[cfg(target_os = "linux")]
            ClipboardImageRead::Remote(read) => {
                let wake = self.wake_handle();
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_worker = Arc::clone(&cancel);
                let (tx, result) = std::sync::mpsc::channel();
                let Ok(worker) = std::thread::Builder::new()
                    .name("morf-clip-img".into())
                    .spawn(move || {
                        let outcome = read(cancel_worker);
                        let _ = tx.send(outcome);
                        wake.wake();
                    })
                else {
                    return ClipboardImageResponse::Ready(
                        morf_core::ClipboardImageOutcome::Failed(
                            "failed to spawn clipboard image worker".into(),
                        ),
                    );
                };
                ClipboardImageResponse::Pending(ClipboardImageJob {
                    result,
                    cancel,
                    worker: Some(worker),
                })
            }
        }
    }

    /// Blocking compatibility API. Use [`Self::request_clipboard`] in event handlers.
    pub fn clipboard_get(&self) -> Option<String> {
        match self.clipboard_read() {
            ClipboardRead::Ready(text) => text,
            #[cfg(target_os = "linux")]
            ClipboardRead::Failed => None,
            #[cfg(target_os = "linux")]
            ClipboardRead::Remote(read) => match read() {
                ClipboardReadResult::Ready(text) => text,
                ClipboardReadResult::Failed => None,
            },
        }
    }

    pub fn clipboard_set(&mut self, text: &str) -> bool {
        dispatch!(
            &mut self.backend,
            h => {
                if let Some(ok) = h.clipboard_set_override {
                    if ok {
                        h.clipboard = Some(text.to_owned());
                    }
                    ok
                } else {
                    h.clipboard = Some(text.to_owned());
                    true
                }
            },
            w => w.clipboard_set(text)
        )
    }

    pub fn refresh_hz(&self) -> f64 {
        dispatch!(&self.backend, h => h.refresh_hz, w => w.refresh_hz())
    }

    #[allow(unused_variables)]
    pub fn forward_key_to_parent(&mut self, key: NativeKey, mods: NativeMods, pressed: bool) {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.forward_key_to_parent(key, mods, pressed),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.forward_key_to_parent(key, mods, pressed),
            _ => {}
        }
    }

    /// Publishes the keys the editor keeps; the window passes every other key to the host as it arrives.
    #[allow(unused_variables)]
    pub fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        dispatch!(&mut self.backend, _h => {}, w => w.set_key_claims(claims));
    }

    /// Whether something, such as a screen reader, has asked what is in this window. Then the
    /// editor hands over its controls with [`Self::set_access_nodes`] after each frame.
    ///
    /// Linux windows participate once an AT-SPI transport is installed.
    #[must_use]
    pub fn access_requested(&self) -> bool {
        match &self.backend {
            Backend::Headless(_) => false,
            #[cfg(target_os = "linux")]
            Backend::X11(_) | Backend::Wayland(_) => self.at_spi.is_some(),
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.access_requested(),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.access_requested(),
        }
    }

    /// Install or disconnect the Linux accessibility transport.
    #[cfg(target_os = "linux")]
    pub fn set_at_spi_transport(&mut self, transport: Option<Box<dyn crate::AtSpiTransport>>) {
        self.at_spi = transport.map(|t| (t, crate::AccessTree::default()));
    }

    /// Publish a complete frame. Invalid input clears stale action targets.
    pub fn set_access_nodes(&mut self, nodes: Vec<crate::AccessNode>) {
        self.set_access_tree(crate::AccessTree::new(nodes).unwrap_or_default());
    }

    pub fn set_access_tree(&mut self, tree: crate::AccessTree) {
        match &mut self.backend {
            Backend::Headless(_) => (),
            #[cfg(target_os = "linux")]
            Backend::X11(_) | Backend::Wayland(_) => {
                if let Some((transport, current)) = &mut self.at_spi {
                    transport.publish(&tree);
                    *current = tree;
                }
            }
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.set_access_nodes(tree.into_nodes()),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.set_access_nodes(tree.into_nodes()),
        }
    }

    /// Request focus without treating submission as an acknowledgement.
    /// Returns the observed focus when available. Subsequent changes arrive via [`NativeEvent::FocusChanged`].
    pub fn request_focus(&mut self, focused: bool) -> Option<bool> {
        if let Backend::Headless(h) = &mut self.backend {
            if focused {
                h.focus_request_count = h.focus_request_count.saturating_add(1);
                let granted = h.focus_request_override.unwrap_or(true);
                h.focused = granted;
                return Some(granted);
            }
            h.focused = false;
            return Some(false);
        }
        let state = self.set_keyboard_focus(focused);
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.observed_focus(),
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.observed_focus(),
            Backend::Headless(_) => Some(state),
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => Some(state),
            #[cfg(target_os = "macos")]
            Backend::AppKit(_) => Some(state),
        }
    }

    /// Requests or releases OS keyboard focus for this window.
    ///
    /// Legacy return value can reflect intent. Use [`Self::request_focus`] for observed state.
    #[allow(unused_variables)]
    pub fn set_keyboard_focus(&mut self, focused: bool) -> bool {
        match &mut self.backend {
            Backend::Headless(h) => {
                h.focused = focused;
                focused
            }
            #[cfg(target_os = "linux")]
            Backend::X11(w) => {
                w.set_keyboard_focus(focused);
                focused
            }
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => {
                w.set_keyboard_focus(focused);
                focused
            }
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.set_keyboard_focus(focused),
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.set_keyboard_focus(focused),
        }
    }

    #[allow(unused_variables)]
    pub fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        if !self.dnd_pending.is_empty() {
            return true;
        }
        dispatch!(
            &mut self.backend,
            h => {
                let woke = h.wake.swap(false, Ordering::AcqRel);
                #[cfg(not(target_arch = "wasm32"))]
                if !woke
                    && let Some(ms) = timeout_ms
                    && ms > 0
                {
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(ms.min(2))));
                    return h.wake.swap(false, Ordering::AcqRel);
                }
                woke
            },
            w => w.wait_events_timeout(timeout_ms)
        )
    }

    #[allow(unused_variables)]
    /// Dispatches pending thread-level OS messages for standalone top-level event loops without
    /// holding a `&mut NativeWindow` borrow.
    ///
    /// On Windows, calling this before draining `poll_events` allows modal drag-resize callbacks
    /// (`WM_ENTERSIZEMOVE` -> `WM_SIZE` / modal repaint timer) to drive live resize frames
    /// re-entrantly without borrowing conflicts. On other platforms this is a no-op.
    pub fn pump_standalone_os_messages() {
        #[cfg(target_os = "windows")]
        win32::pump_standalone_thread_messages();
    }

    pub fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        dispatch!(&mut self.backend, h => h.queue.drain_into(out), w => w.poll_events(out));
        #[cfg(target_os = "linux")]
        if let Some((transport, tree)) = &mut self.at_spi {
            let mut queue = NativeInputQueue::default();
            for _ in 0..64 {
                let Some((id, action)) = transport.next_action() else {
                    break;
                };
                tree.dispatch(id, action, &mut queue);
            }
            queue.drain_into(out);
        }
        out.append(&mut self.dnd_pending);
        #[cfg(not(target_arch = "wasm32"))]
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), out);
    }

    /// Queues a synthetic [`NativeEvent`] on headless windows (for integration tests and offscreen hosts).
    #[allow(irrefutable_let_patterns)]
    pub fn push_event(&mut self, ev: NativeEvent) {
        if let Backend::Headless(h) = &mut self.backend {
            h.queue.push(ev);
            h.wake.store(true, Ordering::Release);
        }
    }

    /// Updates or disables the OS IME candidate/composition cursor rectangle (logical window coordinates).
    pub fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        dispatch!(&mut self.backend, h => h.ime_cursor_rect = rect, w => w.set_ime_cursor_rect(rect));
    }

    /// Queues a synthetic [`NativeImeEvent`] on headless windows for tests.
    #[allow(irrefutable_let_patterns)]
    pub fn push_ime_event(&mut self, ev: NativeImeEvent) {
        self.push_event(NativeEvent::Ime(ev));
    }

    /// Queues a synthetic inbound OS file-drop event on headless windows.
    #[allow(irrefutable_let_patterns)]
    pub fn push_file_drop(&mut self, ev: crate::dnd::InboundDropEvent) {
        self.push_event(NativeEvent::FileDrop(ev));
    }

    /// Overrides surface readiness on headless windows (simulating delayed Wayland `ack_configure`).
    pub fn set_headless_surface_ready(&mut self, ready: bool) {
        if let Backend::Headless(h) = &mut self.backend {
            h.surface_ready = ready;
            if ready {
                h.wake.store(true, Ordering::Release);
            }
        }
    }

    /// Presents a straight-alpha sRGB `RGBA8` pixel buffer (matching MORF's software `Pixmap`).
    pub fn present_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), WindowError> {
        self.present_rgba8_with_alpha(width, height, rgba, CpuAlphaMode::Straight)
    }

    /// Presents an sRGB `RGBA8` pixel buffer carrying an explicit [`CpuAlphaMode`], premultiplying
    /// once at OS presentation sinks that require premultiplied alpha.
    pub fn present_rgba8_with_alpha(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        alpha: CpuAlphaMode,
    ) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(width, height, rgba, alpha, None)
    }

    /// Presents an sRGB `RGBA8` pixel buffer with optional `[x, y, rw, rh]` physical pixel damage
    /// rectangles. Passing `None` or an empty slice performs a full-frame upload/blit; backends
    /// also force a full-frame upload whenever a backing buffer is newly allocated, resized, or
    /// invalidated.
    pub fn present_rgba8_damage_with_alpha(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        alpha: CpuAlphaMode,
        damage: Option<&[[u32; 4]]>,
    ) -> Result<(), WindowError> {
        let exp = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(WindowError::InvalidDimensions)?;
        if width == 0 || height == 0 || rgba.len() != exp {
            return Err(WindowError::InvalidDimensions);
        }
        self.width = width;
        self.height = height;
        dispatch!(
            &mut self.backend,
            h => {
                if h.present_error {
                    h.damage_tracker.invalidate_all();
                    return Err(WindowError::PresentFailed);
                }
                if !h.surface_ready || h.cpu_present_deferred {
                    h.damage_tracker.invalidate_all();
                    return Ok(());
                }
                if h.pixels_size != (width, height) || h.pixels.len() != rgba.len() {
                    h.damage_tracker.invalidate_all();
                    h.pixels_size = (width, height);
                }
                let (copy_plan, surface_plan) =
                    h.damage_tracker.plan_slot(0, width, height, alpha, damage);
                copy_rgba8_plan(rgba, width, height, &mut h.pixels, &copy_plan);
                h.last_alpha_mode = alpha;
                h.last_present_damage = match &surface_plan {
                    CpuDamagePlan::Rects(rects) => Some(rects.clone()),
                    CpuDamagePlan::Full => None,
                    CpuDamagePlan::Empty => Some(Vec::new()),
                };
                if !surface_plan.is_empty() {
                    h.damage_tracker
                        .mark_presented(0, width, height, alpha, &surface_plan);
                }
                Ok(())
            },
            w => w.present_rgba8_damage_with_alpha(width, height, rgba, alpha, damage)
        )
    }

    pub fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        let next = min.filter(|&(w, h)| w > 0 && h > 0);
        if self.min_size == next {
            return;
        }
        self.min_size = next;
        dispatch!(&mut self.backend, _h => {}, w => w.set_min_size(self.min_size));
    }

    /// Sets interactive resize constraints (min/max/increment/aspect ratio in logical points)
    /// for a top-level window.
    #[allow(unused_variables)]
    pub fn set_resize_limits(&mut self, limits: WindowResizeLimits) {
        self.min_size = limits
            .min_size
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| {
                let s = self.scale_factor().clamp(0.25, 8.0);
                (
                    (f64::from(w) * s).round().max(1.0) as u32,
                    (f64::from(h) * s).round().max(1.0) as u32,
                )
            });
        dispatch!(&mut self.backend, _h => {}, w => w.set_resize_limits(limits));
    }

    /// Resizes this window's client area to `(width, height)` in logical points,
    /// converting to physical pixels using the current backing scale factor.
    pub fn resize_logical(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let s = self.scale_factor().clamp(0.25, 8.0);
        let pw = (f64::from(width) * s).round().max(1.0) as u32;
        let ph = (f64::from(height) * s).round().max(1.0) as u32;
        self.resize(pw, ph);
    }

    /// Returns the window's current client area size in logical points.
    #[must_use]
    pub fn content_logical_size(&self) -> (u32, u32) {
        let s = self.scale_factor().clamp(0.25, 8.0);
        dispatch!(
            &self.backend,
            _h => (
                (f64::from(self.width) / s).round().max(1.0) as u32,
                (f64::from(self.height) / s).round().max(1.0) as u32,
            ),
            w => w.content_logical_size()
        )
    }

    /// Centers an embedded child window/subview inside this top-level outer window when
    /// the outer frame is larger than the child's logical size (e.g. maximized past bounds).
    #[allow(unused_variables)]
    pub fn center_child(&mut self, child_logical_size: (u32, u32)) {
        match &mut self.backend {
            Backend::Headless(_) => {}
            #[cfg(target_os = "linux")]
            Backend::X11(w) => w.center_child(),
            #[cfg(target_os = "linux")]
            Backend::Wayland(_) => {}
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => {}
            #[cfg(target_os = "macos")]
            Backend::AppKit(w) => w.center_child(child_logical_size),
        }
    }

    pub const fn min_size(&self) -> Option<(u32, u32)> {
        self.min_size
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.width = width;
        self.height = height;
        dispatch!(
            &mut self.backend,
            h => h.pixels.resize(
                (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4),
                0,
            ),
            w => w.resize(width, height)
        );
    }

    /// Whether a plugin host decides this window's size. See [`Self::set_host_sized`].
    #[must_use]
    pub const fn host_sized(&self) -> bool {
        self.host_sized
    }

    /// Tells the window that a plugin host governs its minimum-size constraints through
    /// [`Self::resize`].
    pub fn set_host_sized(&mut self) {
        self.host_sized = true;
    }

    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns the active OS pointer cursor shape.
    #[must_use]
    pub const fn cursor(&self) -> NativeCursor {
        self.cursor
    }

    /// Sets the OS pointer cursor icon (deduplicated when unchanged).
    pub fn set_cursor(&mut self, cursor: NativeCursor) {
        if self.cursor == cursor {
            return;
        }
        self.cursor = cursor;
        dispatch!(&mut self.backend, _h => {}, w => w.set_cursor(cursor));
    }

    /// Returns the OS-native surface handle for zero-unsafe GPU swapchain creation, or `None` on headless windows.
    #[must_use]
    pub fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        dispatch!(&self.backend, _h => None, w => w.raw_surface_handle())
    }

    /// True when the native surface has completed any required compositor configuration handshake
    /// (such as Wayland `xdg_surface::configure` / `zwlr_layer_surface_v1::configure`) or Win32
    /// window validity / non-minimized readiness, and can legally receive CPU or GPU buffer commits.
    #[must_use]
    pub fn surface_ready(&self) -> bool {
        match &self.backend {
            Backend::Headless(h) => h.surface_ready,
            #[cfg(target_os = "linux")]
            Backend::Wayland(w) => w.surface_ready(),
            #[cfg(target_os = "linux")]
            Backend::X11(_) => true,
            #[cfg(target_os = "windows")]
            Backend::Win32(w) => w.surface_ready(),
            #[cfg(target_os = "macos")]
            Backend::AppKit(_) => true,
        }
    }

    pub fn headless_pixels(&self) -> Option<&[u8]> {
        Some(&self.headless()?.pixels)
    }
    pub fn pixels(&self) -> Option<&[u8]> {
        self.headless_pixels()
    }

    /// Drains outbound file drags recorded on headless windows.
    #[allow(unreachable_patterns)]
    pub fn take_outbound_drags(
        &mut self,
    ) -> Vec<(Vec<std::path::PathBuf>, Option<crate::dnd::DragPreview>)> {
        match &mut self.backend {
            Backend::Headless(h) => std::mem::take(&mut h.outbound_drags),
            _ => Vec::new(),
        }
    }

    /// Starts a native OS outbound file drag to the host DAW or desktop via `matari-audio-drag-and-drop`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_file_drag(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        preview: Option<crate::dnd::DragPreview>,
    ) -> Result<(), String> {
        use matari_audio_drag_and_drop as dnd;
        let mut files = dnd::FileSet::try_from_paths(paths).map_err(|e| e.to_string())?;
        if let Some(p) = &preview {
            let bgra = dnd_outbound::rgba8_to_premul_bgra8(&p.rgba8);
            let img = dnd::DragImage::new(p.width as usize, p.height as usize, bgra)
                .map_err(|e| format!("{e:?}"))?;
            files = files.with_preview(dnd::DragPreview::Bitmap(img));
        }
        if let Backend::Headless(h) = &mut self.backend {
            h.outbound_drags.push((files.into_paths(), preview));
            h.queue.extend([
                NativeEvent::OutboundDrag(crate::dnd::OutboundDragEvent::Started),
                NativeEvent::OutboundDrag(crate::dnd::OutboundDragEvent::Finished(
                    crate::dnd::OutboundDragOutcome::Copied,
                )),
            ]);
            h.wake.store(true, Ordering::Release);
            return Ok(());
        }
        if crate::external::denied() {
            return Err("external file drag denied".into());
        }
        let Some(raw) = self.raw_surface_handle() else {
            return Err("window has no native surface handle".into());
        };
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), &mut self.dnd_pending);
        #[cfg(target_os = "windows")]
        let win32_pre_up_seq = if let Backend::Win32(w) = &mut self.backend {
            Some(w.prepare_outbound_drag())
        } else {
            None
        };
        let (start_res, adapter_err) = {
            let mut adapter = dnd_outbound::RawDragAdapter {
                raw,
                backend: &mut self.backend,
                start_err: None,
            };
            let res = self
                .dnd_ctrl
                .start_outbound(&mut adapter, files)
                .map_err(|e| format!("{e:?}"));
            (res, adapter.start_err)
        };
        #[cfg(target_os = "windows")]
        if let (Some(seq), Backend::Win32(w)) = (win32_pre_up_seq, &mut self.backend) {
            w.finish_outbound_drag(seq);
        }
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), &mut self.dnd_pending);
        if !self.dnd_pending.is_empty() {
            self.wake_handle().wake();
        }
        start_res?;
        adapter_err.map_or(Ok(()), Err)
    }

    pub fn close(self) {}
}

/// Pure Win32 surface readiness predicate shared with `Win32Window::surface_ready`:
/// a Win32 HWND can receive GPU swapchain attachment or CPU commits only while alive,
/// still a valid window (`IsWindow`), and not minimized (`!IsIconic(root)`).
#[inline]
#[must_use]
#[cfg_attr(
    not(target_os = "windows"),
    allow(
        dead_code,
        reason = "exercised on Windows and cross-platform unit tests"
    )
)]
pub(crate) const fn win32_surface_ready(
    alive: bool,
    is_window: bool,
    root_is_iconic: bool,
) -> bool {
    alive && is_window && !root_is_iconic
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.dnd_ctrl.cancel_outbound();
        dispatch!(&mut self.backend, _h => {}, w => w.destroy());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_surface_ready_blocks_minimized_or_invalid_hwnd() {
        assert!(win32_surface_ready(true, true, false));
        assert!(!win32_surface_ready(true, true, true));
        assert!(!win32_surface_ready(true, false, false));
        assert!(!win32_surface_ready(false, true, false));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_eventfd_wake_handle_wakes_poll_immediately() {
        let wfd = Arc::new(linux_sys::WakeFd::new());
        assert!(wfd.raw() >= 0, "eventfd creation must succeed on Linux");
        let handle = WakeHandle(WakeInner::EventFd(Arc::clone(&wfd)));
        assert_eq!(
            linux_sys::poll_two_fds(-1, &wfd, Some(0)),
            (false, false, false)
        );
        handle.wake();
        handle.wake();
        assert_eq!(
            wfd.drain(),
            1,
            "repeat wakes before a drain must cost one eventfd write"
        );
        let h2 = handle.clone();
        let t = std::thread::spawn(move || {
            h2.wake();
        });
        let (_, woke, disc) = linux_sys::poll_two_fds(-1, &wfd, Some(500));
        t.join().expect("join");
        assert!(
            woke && !disc,
            "eventfd WakeHandle must wake poll_two_fds from another thread"
        );
        assert_eq!(
            linux_sys::poll_two_fds(-1, &wfd, Some(0)),
            (false, false, false),
            "eventfd must be drained after wake"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_poll_two_fds_detects_pollhup_disconnect() {
        unsafe extern "C" {
            fn pipe(fds: *mut std::ffi::c_int) -> std::ffi::c_int;
            fn close(fd: std::ffi::c_int) -> std::ffi::c_int;
        }
        let mut fds = [-1; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        unsafe {
            close(fds[1]);
        }
        let wfd = linux_sys::WakeFd::new();
        let (ready, woke, disc) = linux_sys::poll_two_fds(fds[0], &wfd, Some(50));
        unsafe {
            close(fds[0]);
        }
        assert!(
            !ready && !woke && disc,
            "closed pipe write end must report POLLHUP disconnect"
        );
    }

    #[test]
    fn win32_unicode_clipboard_requires_nul_and_valid_utf16() {
        assert_eq!(
            decode_win32_unicode_clipboard(&[b'O' as u16, b'K' as u16, 0, b'X' as u16]).as_deref(),
            Some("OK")
        );
        assert_eq!(
            decode_win32_unicode_clipboard(&[b'O' as u16, b'K' as u16]),
            None,
            "unterminated buffer must be rejected"
        );
        assert_eq!(
            decode_win32_unicode_clipboard(&[0xD800, 0]),
            None,
            "unpaired UTF-16 surrogate must be rejected"
        );
    }

    #[test]
    fn win32_dwm_system_backdrop_gates_strictly_on_win11_22h2_build_22621() {
        assert!(
            !win32_supports_system_backdrop(10, 19_045),
            "Windows 10 22H2 must NOT use DWMWA_SYSTEMBACKDROP_TYPE"
        );
        assert!(
            !win32_supports_system_backdrop(10, 22_000),
            "Windows 11 21H2 must NOT use DWMWA_SYSTEMBACKDROP_TYPE"
        );
        assert!(!win32_supports_system_backdrop(10, 22_620));
        assert!(
            win32_supports_system_backdrop(10, 22_621),
            "Windows 11 22H2 (22621) supports attr 38"
        );
        assert!(
            win32_supports_system_backdrop(10, 26_100),
            "Windows 11 24H2 supports attr 38"
        );
        assert!(win32_supports_system_backdrop(11, 0));

        assert_eq!(
            win32_backdrop_cap(false, 10, 22_621),
            crate::Backdrop::Opaque
        );
        assert_eq!(
            win32_backdrop_cap(true, 10, 19_045),
            crate::Backdrop::Opaque,
            "Windows 10 22H2 must stay Opaque to avoid washed-out gray glass"
        );
        assert_eq!(
            win32_backdrop_cap(true, 10, 22_000),
            crate::Backdrop::Opaque,
            "Windows 11 21H2 lacks DWMWA_SYSTEMBACKDROP_TYPE and must stay Opaque"
        );
        assert_eq!(
            win32_backdrop_cap(true, 10, 22_621),
            crate::Backdrop::Frosted
        );

        assert_eq!(win32_dark_mode_attr(10, 17_763), None);
        assert_eq!(win32_dark_mode_attr(10, 18_362), Some(19));
        assert_eq!(win32_dark_mode_attr(10, 19_041), Some(20));
        assert_eq!(win32_dark_mode_attr(10, 19_045), Some(20));
        assert_eq!(win32_dark_mode_attr(10, 22_621), Some(20));
        assert_eq!(win32_dark_mode_attr(11, 0), Some(20));

        let (style, ex_style) = win32_embedded_window_styles();
        assert_ne!(
            style & 0x4000_0000,
            0,
            "embedded Win32 window must be WS_CHILD"
        );
        assert_eq!(
            style & 0x1000_0000,
            0,
            "embedded CreateWindowExW should defer WS_VISIBLE until state is installed"
        );
        assert_ne!(
            ex_style & 0x0000_0004,
            0,
            "embedded Win32 window must include WS_EX_NOPARENTNOTIFY"
        );
    }

    #[test]
    fn win32_modifier_vk_dlg_code_and_space_char_race_handling() {
        for vk in [
            0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
        ] {
            assert!(
                is_win_modifier_vk(vk),
                "0x{vk:02X} must be recognized as a modifier VK"
            );
        }
        for vk in [0x08, 0x09, 0x0D, 0x1B, 0x20, 0x41, 0x5A] {
            assert!(
                !is_win_modifier_vk(vk),
                "0x{vk:02X} must NOT be classified as a pure modifier VK"
            );
        }

        assert_eq!(MA_ACTIVATE, 1);
        assert_eq!(win32_dlg_code(false, false), 0);
        assert_eq!(win32_dlg_code(false, true), 0x0085);
        assert_eq!(win32_dlg_code(true, false), 0x0085);

        let mods = NativeMods::default();
        // Normal batch: WM_KEYDOWN(VK_SPACE) + WM_CHAR(' ') merges into one Space event.
        let mut events = vec![NativeEvent::KeyDown {
            key: NativeKey::Space,
            code: None,
            text: String::new(),
            mods,
            repeat: false,
        }];
        let mut last_vk = Some(0x20);
        win32_apply_char(&mut events, &mut last_vk, ' ', mods);
        assert_eq!(
            events,
            vec![NativeEvent::KeyDown {
                key: NativeKey::Space,
                code: None,
                text: " ".to_owned(),
                mods,
                repeat: false,
            }]
        );
        assert_eq!(last_vk, None);

        // Drained race: poll_events drained WM_KEYDOWN(VK_SPACE) before WM_CHAR(' ') arrived.
        // Duplicate WM_CHAR(' ') must NOT fire a second Space OR emit NativeKey::Char(' ').
        events.clear();
        last_vk = Some(0x20);
        win32_apply_char(&mut events, &mut last_vk, ' ', mods);
        assert!(
            events.is_empty(),
            "drained VK_SPACE + WM_CHAR(' ') must not emit duplicate or Char(' ')"
        );
        assert_eq!(last_vk, None);

        // Standalone injected WM_CHAR(' ') with no preceding VK_SPACE maps to NativeKey::Space.
        win32_apply_char(&mut events, &mut last_vk, ' ', mods);
        assert_eq!(
            events,
            vec![NativeEvent::KeyDown {
                key: NativeKey::Space,
                code: None,
                text: " ".to_owned(),
                mods,
                repeat: false,
            }]
        );
    }

    #[test]
    fn macos_coordinate_flip_and_key_fidelity() {
        // Primary display height 900pt, menu bar 25pt at top, dock 48pt at bottom:
        // AppKit visibleFrame = (0, 48, 1440, 827) -> top-left work area = (0, 25, 1440, 827).
        let wa = macos_screen_rect_to_top_left((0.0, 48.0, 1440.0, 827.0), 900.0);
        assert_eq!(wa, (0, 25, 1440, 827));

        // Floating window placed at top-left (100, 125) with size (300, 200) ->
        // AppKit bottom-left origin = (100.0, 900 - 125 - 200 = 575.0).
        let origin = macos_top_left_to_screen_origin((100, 125), (300, 200), 900.0);
        assert_eq!(origin, (100.0, 575.0));

        // Round-trip: converting AppKit rect (100, 575, 300, 200) back to top-left yields (100, 125, 300, 200).
        assert_eq!(
            macos_screen_rect_to_top_left((origin.0, origin.1, 300.0, 200.0), 900.0),
            (100, 125, 300, 200)
        );

        // charactersIgnoringModifiers preserves 'c' even when Ctrl+C produces empty/control characters
        // or Option+C produces 'ç'.
        assert_eq!(macos_key_from_parts(8, "c", ""), NativeKey::Char('c'));
        assert_eq!(macos_key_from_parts(8, "c", "ç"), NativeKey::Char('c'));
        assert_eq!(macos_key_from_parts(36, "\r", "\r"), NativeKey::Enter);
        assert_eq!(macos_key_from_parts(114, "", ""), NativeKey::Insert);
        assert_eq!(macos_key_from_parts(116, "", ""), NativeKey::PageUp);
        assert_eq!(macos_key_from_parts(121, "", ""), NativeKey::PageDown);
        for (code, n) in [
            (122, 1),
            (120, 2),
            (99, 3),
            (118, 4),
            (96, 5),
            (97, 6),
            (98, 7),
            (100, 8),
            (101, 9),
            (109, 10),
            (103, 11),
            (111, 12),
        ] {
            assert_eq!(macos_key_from_parts(code, "", ""), NativeKey::F(n));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_keysym_and_evdev_map_function_paging_and_insert_keys() {
        assert_eq!(linux_sys::x11_keysym(0xFF55, ""), NativeKey::PageUp);
        assert_eq!(linux_sys::x11_keysym(0xFF56, ""), NativeKey::PageDown);
        assert_eq!(linux_sys::x11_keysym(0xFF63, ""), NativeKey::Insert);
        assert_eq!(linux_sys::x11_keysym(0xFF9E, ""), NativeKey::Insert);
        for n in 1u8..=12 {
            let ks = 0xFFBE + std::ffi::c_ulong::from(n - 1);
            assert_eq!(linux_sys::x11_keysym(ks, ""), NativeKey::F(n));
        }
    }

    #[test]
    fn headless_backdrop_grant_live_toggle_ime_and_sync_configured_size() {
        let opts = WindowOpenOptions {
            dock: Some(crate::shell::DockOptions::new(
                crate::shell::DockEdge::Left,
                180,
                None,
            )),
            backdrop: crate::Backdrop::Frosted,
            ..WindowOpenOptions::default()
        };
        let mut win =
            NativeWindow::open_with_options(ParentWindow::Headless, 400, 300, "MORF — Dock", opts)
                .expect("open");
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Frosted);
        assert_eq!(
            win.set_backdrop(crate::Backdrop::Translucent),
            crate::Backdrop::Translucent
        );
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Translucent);
        win.set_window_caps(crate::WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: crate::Backdrop::Opaque,
        });
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Opaque);
        assert_eq!(
            win.set_backdrop(crate::Backdrop::Frosted),
            crate::Backdrop::Opaque
        );

        win.sync_configured_size(320, 900);
        assert_eq!(win.size(), (320, 900));
        assert_eq!(win.headless_pixels().expect("pixels").len(), 320 * 900 * 4);

        win.set_ime_cursor_rect(Some(crate::LogicalRect::new(10.0, 20.0, 4.0, 18.0)));
        win.push_ime_event(NativeImeEvent::Preedit("nihon".into()));
        win.push_ime_event(NativeImeEvent::Commit("日本".into()));
        win.push_ime_event(NativeImeEvent::Clear);
        let mut events = Vec::new();
        win.poll_events(&mut events);
        assert_eq!(
            events,
            vec![
                NativeEvent::Ime(NativeImeEvent::Preedit("nihon".into())),
                NativeEvent::Ime(NativeImeEvent::Commit("日本".into())),
                NativeEvent::Ime(NativeImeEvent::Clear),
            ]
        );
    }

    #[test]
    fn native_button_os_mappers_cover_back_forward_and_drop_unknown_codes() {
        // X11: 1=Primary, 2=Middle, 3=Secondary, 8=Back, 9=Forward; wheel 4..=7 and 0/10+ dropped.
        assert_eq!(x11_button(1), Some(NativeButton::Primary));
        assert_eq!(x11_button(2), Some(NativeButton::Middle));
        assert_eq!(x11_button(3), Some(NativeButton::Secondary));
        assert_eq!(x11_button(8), Some(NativeButton::Back));
        assert_eq!(x11_button(9), Some(NativeButton::Forward));
        for unknown in [0, 4, 5, 6, 7, 10, 11, 255] {
            assert_eq!(x11_button(unknown), None, "x11 button {unknown}");
        }

        // Wayland: BTN_LEFT..=BTN_EXTRA; unknown codes dropped (never truncated via `other & 0xFF`).
        assert_eq!(wayland_button(0x110), Some(NativeButton::Primary));
        assert_eq!(wayland_button(0x111), Some(NativeButton::Secondary));
        assert_eq!(wayland_button(0x112), Some(NativeButton::Middle));
        assert_eq!(wayland_button(0x113), Some(NativeButton::Back));
        assert_eq!(wayland_button(0x114), Some(NativeButton::Forward));
        for unknown in [0, 0x10F, 0x115, 0x116, 0x210, 0xFFFF] {
            assert_eq!(wayland_button(unknown), None, "wayland button {unknown:#x}");
        }

        // macOS otherMouseDown:/otherMouseUp:: 2=Middle, 3=Back, 4=Forward; other numbers dropped.
        assert_eq!(macos_other_button(2), Some(NativeButton::Middle));
        assert_eq!(macos_other_button(3), Some(NativeButton::Back));
        assert_eq!(macos_other_button(4), Some(NativeButton::Forward));
        for unknown in [-1, 0, 1, 5, 6, 31] {
            assert_eq!(
                macos_other_button(unknown),
                None,
                "macos buttonNumber {unknown}"
            );
        }

        // Unified Win32 mouse down/up decoder covers Primary/Secondary/Middle/XButton1/XButton2.
        assert_eq!(win32_button(0x0201, 0), Some((NativeButton::Primary, true)));
        assert_eq!(
            win32_button(0x0202, 0),
            Some((NativeButton::Primary, false))
        );
        assert_eq!(
            win32_button(0x0204, 0),
            Some((NativeButton::Secondary, true))
        );
        assert_eq!(
            win32_button(0x0205, 0),
            Some((NativeButton::Secondary, false))
        );
        assert_eq!(win32_button(0x0207, 0), Some((NativeButton::Middle, true)));
        assert_eq!(win32_button(0x0208, 0), Some((NativeButton::Middle, false)));
        assert_eq!(
            win32_button(0x020B, 1usize << 16),
            Some((NativeButton::Back, true))
        );
        assert_eq!(
            win32_button(0x020B, (1usize << 16) | 0x0001),
            Some((NativeButton::Back, true))
        );
        assert_eq!(
            win32_button(0x020C, 2usize << 16),
            Some((NativeButton::Forward, false))
        );
        for unknown in [0usize, 3usize << 16, 0xFFFFusize << 16] {
            assert_eq!(
                win32_button(0x020B, unknown),
                None,
                "win32 xbutton {unknown:#x}"
            );
            assert_eq!(
                win32_button(0x020C, unknown),
                None,
                "win32 xbutton up {unknown:#x}"
            );
        }
        assert_eq!(win32_button(0x0200, 0), None);
    }

    #[test]
    fn win32_forward_key_guard_and_extended_lparam() {
        const WS_CHILD: u32 = 0x4000_0000;
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        const WS_POPUP: u32 = 0x8000_0000;

        // Owned top-level popups have a non-null owner handle but lack WS_CHILD; they must never
        // forward keys as embedded children.
        assert!(!win32_is_embedded_child_flags(false, WS_CHILD));
        assert!(!win32_is_embedded_child_flags(true, WS_OVERLAPPEDWINDOW));
        assert!(!win32_is_embedded_child_flags(true, WS_POPUP));
        assert!(win32_is_embedded_child_flags(true, WS_CHILD));

        for ext_key in [
            NativeKey::Insert,
            NativeKey::Delete,
            NativeKey::Home,
            NativeKey::End,
            NativeKey::PageUp,
            NativeKey::PageDown,
            NativeKey::Left,
            NativeKey::Right,
            NativeKey::Up,
            NativeKey::Down,
        ] {
            let down = win32_forwarded_key_lparam(ext_key, 0x4B, true) as usize;
            let up = win32_forwarded_key_lparam(ext_key, 0x4B, false) as usize;
            assert_eq!(down & 0x01FF_FFFF, (0x4B << 16) | 0x0100_0001);
            assert_eq!(up & 0x01FF_FFFF, (0x4B << 16) | 0x0100_0001);
            assert_eq!(down >> 30, 0);
            assert_eq!(up >> 30, 0b11);
        }
        let char_down = win32_forwarded_key_lparam(NativeKey::Char('a'), 0x1E, true) as usize;
        assert_eq!(char_down & 0x0100_0000, 0);
        assert_eq!(char_down, (0x1E << 16) | 1);
    }

    #[test]
    fn reset_reason_preserves_x11_focus_out_invariant_and_cancels_pointer_only_when_appropriate() {
        // FocusLost and KeyboardLost MUST NEVER cancel held pointer buttons.
        for reason in [ResetReason::FocusLost, ResetReason::KeyboardLost] {
            assert!(!reason.cancels_pointer());
            assert!(reason.resets_keyboard());
            let mut held = NativeButtons::EMPTY;
            held.insert(NativeButton::Primary);
            let mut q = NativeInputQueue::new();
            assert!(!apply_pointer_reset(reason, &mut held, false, &mut q));
            assert!(held.contains(NativeButton::Primary));
            assert!(q.is_empty());
        }

        // Unmapped / PointerLost / CaptureCancelled / Destroyed emit PointerCancel iff held.
        for reason in [
            ResetReason::Unmapped,
            ResetReason::PointerLost,
            ResetReason::CaptureCancelled,
            ResetReason::Destroyed,
        ] {
            assert!(reason.cancels_pointer());
            assert_eq!(reason.resets_keyboard(), reason != ResetReason::PointerLost);

            // Empty -> no spurious PointerCancel.
            let mut empty = NativeButtons::EMPTY;
            let mut q = NativeInputQueue::new();
            assert!(!apply_pointer_reset(reason, &mut empty, false, &mut q));
            assert!(q.is_empty());

            // Button held -> clears mask and emits PointerCancel.
            let mut held = NativeButtons::EMPTY;
            held.insert(NativeButton::Primary);
            assert!(apply_pointer_reset(reason, &mut held, false, &mut q));
            assert!(held.is_empty());
            let mut out = Vec::new();
            q.drain_into(&mut out);
            assert_eq!(out, vec![NativeEvent::PointerCancel]);

            // Touch held with no mouse buttons -> also emits PointerCancel.
            let mut no_btn = NativeButtons::EMPTY;
            let mut q2 = NativeInputQueue::new();
            assert!(apply_pointer_reset(reason, &mut no_btn, true, &mut q2));
            let mut out2 = Vec::new();
            q2.drain_into(&mut out2);
            assert_eq!(out2, vec![NativeEvent::PointerCancel]);
        }
    }

    #[test]
    fn scale_state_resolves_host_override_clamps_and_restores_os_scale() {
        let mut s = ScaleState::new(1.5);
        assert_eq!(s.effective(), 1.5);
        assert_eq!(s.os(), 1.5);
        assert!(!s.has_host_override());

        // OS update without host_override updates effective and returns Some(next).
        assert_eq!(s.on_os_scale(2.0, f64::EPSILON), Some(2.0));
        assert_eq!(s.effective(), 2.0);
        assert_eq!(s.on_os_scale(2.0, 1e-4), None);

        // Explicit host_override = Some(1.0) wins over OS scale and suppresses OS scale changes
        // while still recording latest os scale so clearing restores it.
        assert_eq!(s.set_host_override(Some(1.0)), 1.0);
        assert!(s.has_host_override());
        assert_eq!(s.on_os_scale(2.5, f64::EPSILON), None);
        assert_eq!(s.os(), 2.5);
        assert_eq!(s.effective(), 1.0);

        // Clearing host_override restores the latest recorded OS scale.
        assert_eq!(s.set_host_override(None), 2.5);
        assert!(!s.has_host_override());

        // Manual scale updates os when no override is active, and updates override when active.
        assert_eq!(s.set_manual_scale(1.75), Some(1.75));
        assert_eq!(s.os(), 1.75);
        assert_eq!(s.set_host_override(Some(1.25)), 1.25);
        assert_eq!(s.set_manual_scale(1.5), Some(1.5));
        assert_eq!(s.os(), 1.75);
        assert_eq!(s.effective(), 1.5);
        assert_eq!(s.set_manual_scale(f64::NAN), None);
        assert_eq!(s.set_host_override(None), 1.75);
        assert_eq!(s.on_os_scale(2.5, f64::EPSILON), Some(2.5));

        // Invalid / out-of-range inputs are sanitized & clamped to [0.25, 8.0].
        assert_eq!(s.set_host_override(Some(f64::NAN)), 2.5);
        assert_eq!(s.set_host_override(Some(0.0)), 2.5);
        assert_eq!(s.set_host_override(Some(16.0)), 8.0);
        assert_eq!(ScaleState::new(f64::NAN).effective(), 1.0);
        assert_eq!(ScaleState::new(20.0).effective(), 8.0);
        assert_eq!(ScaleState::new(0.05).effective(), 0.25);
    }

    #[test]
    fn win32_scale_for_dpi_clamps_to_quarter_through_eight_x() {
        assert_eq!(win32_scale_for_dpi(0), 0.25);
        assert_eq!(win32_scale_for_dpi(24), 0.25);
        assert_eq!(win32_scale_for_dpi(48), 0.5);
        assert_eq!(win32_scale_for_dpi(96), 1.0);
        assert_eq!(win32_scale_for_dpi(144), 1.5);
        assert_eq!(win32_scale_for_dpi(192), 2.0);
        assert_eq!(win32_scale_for_dpi(576), 6.0);
        assert_eq!(win32_scale_for_dpi(768), 8.0);
        assert_eq!(win32_scale_for_dpi(1200), 8.0);
    }

    #[test]
    fn safe_main_thread_pump_and_dock_outputs_contracts() {
        let outputs = dock_outputs();
        assert!(outputs.iter().all(|s| !s.is_empty()));

        let waker = MainThreadWaker::noop();
        waker.wake();
        waker.set_next_fire(Some(std::time::Duration::from_millis(16)));
        assert!(!waker.is_active());

        #[cfg(not(target_os = "macos"))]
        {
            assert!(!MainThreadPump::is_supported());
            assert!(!MainThreadPump::is_main_thread());
            assert!(!is_macos_main_thread());
            assert_eq!(
                dispatch_on_main_thread(|| {}),
                Err(MainThreadError::UnsupportedPlatform)
            );
            assert_eq!(
                run_on_main_thread(Some(std::time::Duration::from_millis(5)), || 42u32),
                Err(MainThreadError::UnsupportedPlatform)
            );
            let res = MainThreadPump::spawn(|_| 0u32, |_| MainThreadStep::Close);
            assert_eq!(res.unwrap_err(), MainThreadError::UnsupportedPlatform);
        }
    }

    #[test]
    fn native_input_queue_preserves_causal_order_and_coalesces_only_adjacent_compatible_motion() {
        let m0 = NativeMods::default();
        let shift = NativeMods {
            shift: true,
            ..NativeMods::default()
        };
        let mut q = NativeInputQueue::new();
        q.push(NativeEvent::PointerMove(1.0, 2.0, m0));
        q.push(NativeEvent::PointerMove(5.0, 6.0, m0));
        // Modifier change breaks motion coalescing so modifier transitions stay ordered.
        q.push(NativeEvent::PointerMove(7.0, 8.0, shift));
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            7.0,
            8.0,
            shift,
        ));
        q.push(NativeEvent::PointerMove(9.0, 10.0, shift));
        q.push(NativeEvent::PointerMove(11.0, 12.0, shift));
        q.push(NativeEvent::FocusChanged(true));
        q.push(NativeEvent::KeyDown {
            key: NativeKey::Char('a'),
            code: None,
            text: "a".into(),
            mods: m0,
            repeat: false,
        });
        q.push_ime(NativeImeEvent::Preedit("ni".into()));
        q.push_ime(NativeImeEvent::Commit("日".into()));
        q.push_file_drop(crate::dnd::InboundDropEvent::Enter(
            crate::dnd::DropData::Files(vec!["/tmp/a.wav".into()]),
        ));
        q.push(NativeEvent::PointerCancel);
        q.push(NativeEvent::PointerMove(13.0, 14.0, m0));
        q.push(NativeEvent::PointerUp(
            NativeButton::Primary,
            13.0,
            14.0,
            m0,
        ));

        let mut drained = Vec::new();
        q.drain_into(&mut drained);
        assert!(q.is_empty());
        assert_eq!(
            drained,
            vec![
                NativeEvent::PointerMove(5.0, 6.0, m0),
                NativeEvent::PointerMove(7.0, 8.0, shift),
                NativeEvent::PointerDown(NativeButton::Primary, 7.0, 8.0, shift),
                NativeEvent::PointerMove(11.0, 12.0, shift),
                NativeEvent::FocusChanged(true),
                NativeEvent::KeyDown {
                    key: NativeKey::Char('a'),
                    code: None,
                    text: "a".into(),
                    mods: m0,
                    repeat: false,
                },
                NativeEvent::Ime(NativeImeEvent::Preedit("ni".into())),
                NativeEvent::Ime(NativeImeEvent::Commit("日".into())),
                NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Enter(
                    crate::dnd::DropData::Files(vec!["/tmp/a.wav".into()])
                )),
                NativeEvent::PointerCancel,
                NativeEvent::PointerMove(13.0, 14.0, m0),
                NativeEvent::PointerUp(NativeButton::Primary, 13.0, 14.0, m0),
            ],
            "queue must coalesce only adjacent same-modifier PointerMove without reordering across boundaries"
        );

        // Headless NativeWindow::poll_events delivers pointer -> focus -> key -> IME -> file drop in causal order.
        let mut win =
            NativeWindow::open(ParentWindow::Headless, 200, 100, "ordered").expect("open");
        win.push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        win.push_event(NativeEvent::FocusChanged(true));
        win.push_ime_event(NativeImeEvent::Preedit("ka".into()));
        win.push_file_drop(crate::dnd::InboundDropEvent::Leave);
        win.push_ime_event(NativeImeEvent::Commit("か".into()));
        let mut out = Vec::new();
        win.poll_events(&mut out);
        assert_eq!(
            out,
            vec![
                NativeEvent::PointerDown(NativeButton::Primary, 10.0, 10.0, m0),
                NativeEvent::FocusChanged(true),
                NativeEvent::Ime(NativeImeEvent::Preedit("ka".into())),
                NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave),
                NativeEvent::Ime(NativeImeEvent::Commit("か".into())),
            ]
        );
    }

    #[test]
    fn win32_unichar_handshake_surrogate_and_scope_restore_invariants() {
        assert_eq!(win32_decode_unichar(0xFFFF), Win32UniChar::NoCharHandshake);
        assert_eq!(
            win32_decode_unichar('A' as usize),
            Win32UniChar::Scalar('A')
        );
        assert_eq!(
            win32_decode_unichar('🎵' as usize),
            Win32UniChar::Scalar('🎵')
        );
        assert_eq!(win32_decode_unichar(0xD800), Win32UniChar::Invalid);
        assert_eq!(win32_decode_unichar(0xDFFF), Win32UniChar::Invalid);
        assert_eq!(win32_decode_unichar(0x11_0000), Win32UniChar::Invalid);

        // Surrogate pair decoding across WM_CHAR messages: U+1F3B5 ('🎵') = 0xD83C, 0xDFB5.
        let mut hi = None;
        assert_eq!(win32_decode_utf16_char(&mut hi, 0xD83C), None);
        assert_eq!(hi, Some(0xD83C));
        assert_eq!(win32_decode_utf16_char(&mut hi, 0xDFB5), Some('🎵'));
        assert_eq!(hi, None);
        // Orphan low surrogate produces None without panicking.
        assert_eq!(win32_decode_utf16_char(&mut hi, 0xDFB5), None);
        // BMP char after stale high surrogate clears high surrogate.
        assert_eq!(win32_decode_utf16_char(&mut hi, 0xD83C), None);
        assert_eq!(win32_decode_utf16_char(&mut hi, 'x' as u16), Some('x'));
        assert_eq!(hi, None);

        // ScopeRestore executes on normal exit, early return, and panic unwind.
        let restored = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let c = Arc::clone(&restored);
            let _g = ScopeRestore::new(Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
            }));
        }
        assert_eq!(restored.load(Ordering::Relaxed), 1);

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let c = Arc::clone(&restored);
            let _g = ScopeRestore::new(Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
            }));
            panic!("simulated CreateWindowExW unwind");
        }));
        assert_eq!(
            restored.load(Ordering::Relaxed),
            2,
            "ScopeRestore must restore DPI context even across unwind"
        );
    }

    #[test]
    fn win32_ole_reentrant_detach_during_query_and_get_data_never_dereferences_freed_state() {
        use std::sync::atomic::AtomicU32;

        struct FakeEditorState {
            events: NativeInputQueue,
            dropped_flag: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Drop for FakeEditorState {
            fn drop(&mut self) {
                self.dropped_flag.store(true, Ordering::Release);
            }
        }
        struct FakeDropTarget {
            refs: AtomicU32,
            slot: OleDropSlot<FakeEditorState>,
            target_freed: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Drop for FakeDropTarget {
            fn drop(&mut self) {
                self.target_freed.store(true, Ordering::Release);
            }
        }
        struct FakeComPin(*mut FakeDropTarget);
        impl FakeComPin {
            unsafe fn acquire(ptr: *mut FakeDropTarget) -> Self {
                unsafe { (*ptr).refs.fetch_add(1, Ordering::Relaxed) };
                Self(ptr)
            }
        }
        impl Drop for FakeComPin {
            fn drop(&mut self) {
                if unsafe { (*self.0).refs.fetch_sub(1, Ordering::AcqRel) } == 1 {
                    unsafe { drop(Box::from_raw(self.0)) };
                }
            }
        }
        let release_external = |ptr: *mut FakeDropTarget| {
            if unsafe { (*ptr).refs.fetch_sub(1, Ordering::AcqRel) } == 1 {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        };

        // Scenario A: WM_DESTROY fires reentrantly during foreign `IDataObject::QueryGetData`
        // (dt_drag_enter), detaching and freeing editor state + revoking the external COM ref.
        let state_freed_a = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let target_freed_a = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut state_a = Some(Box::new(FakeEditorState {
            events: NativeInputQueue::new(),
            dropped_flag: Arc::clone(&state_freed_a),
        }));
        let state_a_ptr: *mut FakeEditorState = state_a.as_mut().unwrap().as_mut();
        let dt_a = Box::into_raw(Box::new(FakeDropTarget {
            refs: AtomicU32::new(1),
            slot: OleDropSlot::new(state_a_ptr),
            target_freed: Arc::clone(&target_freed_a),
        }));
        let mut apply_called_a = false;
        {
            let _pin = unsafe { FakeComPin::acquire(dt_a) };
            let res = unsafe {
                OleDropSlot::run_after_foreign_call(
                    &raw const (*dt_a).slot,
                    || {
                        // Simulate foreign QueryGetData pumping WM_DESTROY -> detach + state free + OLE Release.
                        (*dt_a).slot.detach();
                        drop(state_a.take());
                        release_external(dt_a);
                        assert!(
                            !target_freed_a.load(Ordering::Acquire),
                            "COM pin must keep drop target alive across reentrant RevokeDragDrop Release"
                        );
                        true
                    },
                    |_slot, _st, _ok| {
                        apply_called_a = true;
                    },
                )
            };
            assert!(
                res.is_none(),
                "detached drop target must abort after foreign QueryGetData"
            );
            assert!(state_freed_a.load(Ordering::Acquire));
            assert!(
                !apply_called_a,
                "editor state must never be dereferenced after reentrant detach"
            );
        }
        assert!(
            target_freed_a.load(Ordering::Acquire),
            "drop target must be freed once the COM pin drops"
        );

        // Scenario B: WM_DESTROY fires reentrantly during foreign `IDataObject::GetData` /
        // `ReleaseStgMedium` (dt_drop).
        let state_freed_b = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let target_freed_b = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut state_b = Some(Box::new(FakeEditorState {
            events: NativeInputQueue::new(),
            dropped_flag: Arc::clone(&state_freed_b),
        }));
        let state_b_ptr: *mut FakeEditorState = state_b.as_mut().unwrap().as_mut();
        let dt_b = Box::into_raw(Box::new(FakeDropTarget {
            refs: AtomicU32::new(1),
            slot: OleDropSlot::new(state_b_ptr),
            target_freed: Arc::clone(&target_freed_b),
        }));
        let mut apply_called_b = false;
        {
            let _pin = unsafe { FakeComPin::acquire(dt_b) };
            let res = unsafe {
                OleDropSlot::run_after_foreign_call(
                    &raw const (*dt_b).slot,
                    || {
                        // Simulate foreign GetData / ReleaseStgMedium pumping WM_DESTROY.
                        (*dt_b).slot.detach();
                        drop(state_b.take());
                        release_external(dt_b);
                        vec!["/tmp/reentrant.wav".to_owned()]
                    },
                    |_slot, st, paths| {
                        apply_called_b = true;
                        (*st)
                            .events
                            .push_file_drop(crate::dnd::InboundDropEvent::Drop(
                                crate::dnd::DropData::Files(paths),
                            ));
                    },
                )
            };
            assert!(
                res.is_none(),
                "detached drop target must abort after foreign GetData"
            );
            assert!(state_freed_b.load(Ordering::Acquire));
            assert!(
                !apply_called_b,
                "dt_drop must never dereference detached/freed state"
            );
        }
        assert!(
            target_freed_b.load(Ordering::Acquire),
            "drop target must be freed once the COM pin drops"
        );
    }

    #[test]
    fn macos_unique_objc_class_name_avoids_collisions_across_versions_and_dylibs() {
        let a = macos_unique_objc_class_name("MorfNativeView", "2.0.0", 0x1000_1234);
        let b = macos_unique_objc_class_name("MorfNativeView", "2.0.1", 0x1000_1234);
        let c = macos_unique_objc_class_name("MorfNativeView", "2.0.0", 0x2000_5678);
        assert_ne!(
            a, b,
            "distinct versions must produce distinct ObjC class names"
        );
        assert_ne!(
            a, c,
            "distinct dylib image addresses must produce distinct ObjC class names"
        );
        for name in [&a, &b, &c] {
            assert!(name.starts_with("MorfNativeView_v"));
            assert!(
                name.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'),
                "ObjC class name must be a valid ASCII identifier: {name}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    struct TestPipe {
        read_fd: std::ffi::c_int,
        write_fd: std::ffi::c_int,
    }

    #[cfg(target_os = "linux")]
    impl TestPipe {
        fn new() -> Self {
            unsafe extern "C" {
                fn pipe(fds: *mut std::ffi::c_int) -> std::ffi::c_int;
            }
            let mut fds = [-1; 2];
            assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
            Self {
                read_fd: fds[0],
                write_fd: fds[1],
            }
        }

        fn write_byte(&self) {
            unsafe extern "C" {
                fn write(fd: std::ffi::c_int, buf: *const std::ffi::c_void, n: usize) -> isize;
            }
            let byte = [1u8];
            assert_eq!(unsafe { write(self.write_fd, byte.as_ptr().cast(), 1) }, 1);
        }

        fn drain_byte(&self) {
            unsafe extern "C" {
                fn read(fd: std::ffi::c_int, buf: *mut std::ffi::c_void, n: usize) -> isize;
            }
            let mut buf = [0u8; 4];
            let _ = unsafe { read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for TestPipe {
        fn drop(&mut self) {
            unsafe extern "C" {
                fn close(fd: std::ffi::c_int) -> std::ffi::c_int;
            }
            unsafe {
                close(self.read_fd);
                close(self.write_fd);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_poll_many_fds_detailed_distinguishes_primary_extra_and_timeout() {
        let primary = TestPipe::new();
        let child = TestPipe::new();
        let wake = linux_sys::WakeFd::new();

        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(0)
            ),
            WaitWake::Timeout,
            "idle fds must time out"
        );

        child.write_byte();
        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(50)
            ),
            WaitWake::Extra,
            "readable child fd must report WaitWake::Extra"
        );
        child.drain_byte();

        primary.write_byte();
        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(50)
            ),
            WaitWake::Primary,
            "readable primary fd alone must report WaitWake::Primary"
        );

        // When both primary and extra are readable simultaneously, Extra takes precedence so the
        // coalescing loop breaks and pumps the child window immediately.
        child.write_byte();
        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(50)
            ),
            WaitWake::Extra,
            "simultaneous primary+child readiness must report WaitWake::Extra"
        );
        primary.drain_byte();
        child.drain_byte();

        wake.wake();
        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(50)
            ),
            WaitWake::Primary,
            "wake eventfd alone must report WaitWake::Primary and drain"
        );
        assert_eq!(
            linux_sys::poll_many_fds_detailed(
                Some(primary.read_fd),
                &[child.read_fd],
                &wake,
                Some(0)
            ),
            WaitWake::Timeout,
            "drained wake eventfd must return to Timeout"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_event_fd_mux_multiplexes_children_and_handles_fd_reuse() {
        let primary = TestPipe::new();
        let mut mux = EventFdMux::new(Some(primary.read_fd)).expect("epoll mux");
        let mux_fd = mux.raw_fd();
        let wake = linux_sys::WakeFd::new();

        assert_eq!(
            linux_sys::poll_two_fds(mux_fd, &wake, Some(0)),
            (false, false, false),
            "idle mux must not signal readiness"
        );

        mux.sync_children(&[(9, i32::MAX), (10, mux_fd)]);
        assert_eq!(mux.child_count(), 0, "failed registrations must be retried");
        let child1 = TestPipe::new();
        mux.sync_children(&[(1, child1.read_fd)]);
        assert_eq!(mux.child_count(), 1);

        child1.write_byte();
        let (ready, _, disc) = linux_sys::poll_two_fds(mux_fd, &wake, Some(50));
        assert!(
            ready && !disc,
            "child fd write must wake host-polled mux fd"
        );

        child1.drain_byte();
        assert_eq!(
            linux_sys::poll_two_fds(mux_fd, &wake, Some(0)),
            (false, false, false),
            "draining child fd must return mux to 0 Hz idle"
        );

        // Close child 1 and open child 2 (which will often reuse child1's exact fd number on Linux);
        // keying by (window_id, fd) guarantees child 2 is added cleanly even on fd reuse.
        drop(child1);
        let child2 = TestPipe::new();
        mux.sync_children(&[(2, child2.read_fd)]);
        assert_eq!(mux.child_count(), 1);
        child2.write_byte();
        let (ready, _, disc) = linux_sys::poll_two_fds(mux_fd, &wake, Some(50));
        assert!(
            ready && !disc,
            "new child fd (even when reusing a closed fd number) must wake mux"
        );
        child2.drain_byte();

        // Deregister children while primary still wakes cleanly.
        mux.sync_children(&[]);
        assert_eq!(mux.child_count(), 0);
        child2.write_byte();
        assert_eq!(
            linux_sys::poll_two_fds(mux_fd, &wake, Some(0)),
            (false, false, false),
            "deregistered child fd must no longer wake mux"
        );
        primary.write_byte();
        let (ready, _, disc) = linux_sys::poll_two_fds(mux_fd, &wake, Some(50));
        assert!(
            ready && !disc,
            "primary fd must remain watched after child removal"
        );
        primary.drain_byte();
    }

    #[test]
    fn win32_wake_timer_state_machine_disarms_on_idle_and_ignores_reentrant() {
        assert_eq!(
            win32_next_wake_timer_action(None, EmbeddedWakeOutcome::Active),
            Win32TimerAction::Arm(WIN32_EMBEDDED_PUMP_DEFAULT_MS)
        );
        assert_eq!(
            win32_next_wake_timer_action(
                Some(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
                EmbeddedWakeOutcome::Active
            ),
            Win32TimerAction::NoChange
        );
        assert_eq!(
            win32_next_wake_timer_action(
                Some(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
                EmbeddedWakeOutcome::ActiveAfter(std::time::Duration::from_millis(100))
            ),
            Win32TimerAction::Arm(100)
        );
        assert_eq!(
            win32_next_wake_timer_action(
                Some(100),
                EmbeddedWakeOutcome::ActiveAfter(std::time::Duration::from_millis(100))
            ),
            Win32TimerAction::NoChange
        );
        assert_eq!(
            win32_next_wake_timer_action(Some(100), EmbeddedWakeOutcome::Active),
            Win32TimerAction::Arm(WIN32_EMBEDDED_PUMP_DEFAULT_MS)
        );
        assert_eq!(
            win32_next_wake_timer_action(
                Some(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
                EmbeddedWakeOutcome::Reentrant
            ),
            Win32TimerAction::NoChange
        );
        assert_eq!(
            win32_next_wake_timer_action(None, EmbeddedWakeOutcome::Reentrant),
            Win32TimerAction::NoChange
        );
        assert_eq!(
            win32_next_wake_timer_action(
                Some(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
                EmbeddedWakeOutcome::Idle
            ),
            Win32TimerAction::Disarm
        );
        assert_eq!(
            win32_next_wake_timer_action(None, EmbeddedWakeOutcome::Idle),
            Win32TimerAction::NoChange
        );
    }

    #[test]
    fn macos_filter_event_chars_strips_pua_function_keys_and_controls() {
        assert_eq!(
            filter_macos_event_chars("\u{F729}1A\u{F702}Xb\u{F72B}9"),
            "1AXb9"
        );
        assert_eq!(
            filter_macos_event_chars("\u{F700}\u{F701}\u{F703}\u{F8FF}"),
            ""
        );
        assert_eq!(filter_macos_event_chars("\u{1b}\r\n\x7fok"), "ok");
        assert_eq!(filter_macos_event_chars("é日本語"), "é日本語");
    }

    #[test]
    fn win32_merge_mouse_mods_honors_mk_shift_and_mk_control_wparam_flags() {
        let base = NativeMods {
            shift: false,
            ctrl: false,
            alt: true,
            meta: false,
        };
        let with_shift = win32_merge_mouse_mods(base, 0x0004);
        assert!(with_shift.shift && !with_shift.ctrl && with_shift.alt && !with_shift.meta);

        let with_ctrl = win32_merge_mouse_mods(base, 0x0008);
        assert!(!with_ctrl.shift && with_ctrl.ctrl && with_ctrl.alt && !with_ctrl.meta);

        // Wheel messages carry delta in the high word; only LOWORD MK_* flags should apply.
        let wheel_both = win32_merge_mouse_mods(NativeMods::default(), (120usize << 16) | 0x000C);
        assert!(wheel_both.shift && wheel_both.ctrl && !wheel_both.alt && !wheel_both.meta);

        let already_set = win32_merge_mouse_mods(
            NativeMods {
                shift: true,
                ctrl: false,
                alt: false,
                meta: true,
            },
            0,
        );
        assert!(already_set.shift && !already_set.ctrl && !already_set.alt && already_set.meta);
    }

    #[test]
    fn macos_should_skip_autoresize_prevents_double_delta_when_child_resized_first() {
        // Host called editor.set_size(920, 620) before window.setContentSize:(920, 620).
        assert!(macos_should_skip_autoresize(
            (920.0, 620.0),
            (920.0, 620.0),
            (760.0, 520.0)
        ));
        // Shrink case: editor.set_size(760, 520) before window.setContentSize:(760, 520).
        assert!(macos_should_skip_autoresize(
            (760.0, 520.0),
            (760.0, 520.0),
            (920.0, 620.0)
        ));
        // Normal live superview resize (child still at old size): let AppKit autoresizing run.
        assert!(!macos_should_skip_autoresize(
            (760.0, 520.0),
            (920.0, 620.0),
            (760.0, 520.0)
        ));
        // Chrome-padded host (child smaller than superview): let AppKit autoresizing run.
        assert!(!macos_should_skip_autoresize(
            (760.0, 520.0),
            (1000.0, 750.0),
            (1000.0, 700.0)
        ));
        // No-op superview notification: do not skip.
        assert!(!macos_should_skip_autoresize(
            (920.0, 620.0),
            (920.0, 620.0),
            (920.0, 620.0)
        ));
    }

    #[test]
    fn win32_wheel_unpack_and_pointer_refresh_invariants() {
        // Positive and negative multi-monitor coordinates.
        assert_eq!(win32_unpack_point((240isize << 16) | 120), (120, 240));
        let neg_lp = (((-40i16) as u16 as isize) << 16) | ((-60i16) as u16 as isize);
        assert_eq!(win32_unpack_point(neg_lp), (-60, -40));

        // After WM_MOUSELEAVE (tracking_mouse == false), refresh hover even at the same coordinates.
        assert!(win32_wheel_needs_pointer_move(
            false,
            0,
            (105.0, 151.0),
            (105.0, 151.0)
        ));
        // When coordinates changed without a prior WM_MOUSEMOVE, refresh hover.
        assert!(win32_wheel_needs_pointer_move(
            true,
            0,
            (105.0, 151.0),
            (250.0, 370.0)
        ));
        // Already tracking at the same position: no redundant PointerMove needed.
        assert!(!win32_wheel_needs_pointer_move(
            true,
            0,
            (105.0, 151.0),
            (105.0, 151.0)
        ));
        // During active drag capture: never inject a synthetic PointerMove from wheel coords.
        assert!(!win32_wheel_needs_pointer_move(
            false,
            1,
            (105.0, 151.0),
            (250.0, 370.0)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_named_mutex_serializes_across_processes_and_releases_on_exit_or_sigkill() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        const CHILD_ENV: &str = "MORF_OS_FLOCK_TEST_CHILD_LOCK";
        const READY_MARKER: &str = "MORF_OS_FLOCK_HELD";

        if let Ok(lock_name) = std::env::var(CHILD_ENV) {
            let guard = acquire_named_mutex(&lock_name, 5_000);
            assert!(
                guard._inner.is_some(),
                "child holder failed to acquire Unix named mutex {lock_name}"
            );
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{READY_MARKER}").expect("write ready marker");
            stdout.flush().expect("flush ready marker");
            drop(stdout);
            let mut buf = [0u8; 1];
            let _ = std::io::stdin().read(&mut buf);
        } else {
            let lock_name = format!("test-probe-lock-{}", std::process::id());
            let exe = std::env::current_exe().expect("current test binary");
            let spawn_holder = || {
                let mut child = Command::new(&exe)
                    .arg("--exact")
                    .arg("native_window::tests::unix_named_mutex_serializes_across_processes_and_releases_on_exit_or_sigkill")
                    .arg("--nocapture")
                    .env(CHILD_ENV, &lock_name)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("spawn child holder");
                let stdout = child.stdout.take().expect("child stdout");
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    let n = reader.read_line(&mut line).expect("read child stdout");
                    assert!(n > 0, "child exited before signaling lock acquisition");
                    if line.trim() == READY_MARKER {
                        break;
                    }
                }
                (child, reader)
            };

            // Phase 1: child holds lock -> parent times out cleanly with `None`, then acquires after clean exit.
            let (mut child, _stdout_keepalive) = spawn_holder();
            let started = Instant::now();
            let contended = acquire_named_mutex(&lock_name, 150);
            let waited = started.elapsed();
            assert!(
                contended._inner.is_none(),
                "expected contended acquire_named_mutex to time out with None while child holds lock"
            );
            assert!(
                waited >= Duration::from_millis(120),
                "expected contended acquire_named_mutex to wait out timeout while child holds lock, returned in {waited:?}"
            );
            drop(child.stdin.take());
            let status = child.wait().expect("wait for clean child exit");
            assert!(status.success(), "child holder exited with {status}");
            drop(_stdout_keepalive);

            let acquired = acquire_named_mutex(&lock_name, 1_000);
            assert!(
                acquired._inner.is_some(),
                "parent failed to acquire Unix named mutex after child exited cleanly"
            );
            drop(acquired);

            // Phase 2: child holds lock and is terminated via SIGKILL -> kernel releases flock immediately.
            let (mut doomed, _doomed_stdout) = spawn_holder();
            let contended_before_kill = acquire_named_mutex(&lock_name, 100);
            assert!(
                contended_before_kill._inner.is_none(),
                "expected timeout while second child holds lock"
            );
            doomed.kill().expect("SIGKILL child holder");
            let _ = doomed.wait().expect("reap SIGKILLed child holder");
            drop(_doomed_stdout);

            let acquired_after_kill = acquire_named_mutex(&lock_name, 1_000);
            assert!(
                acquired_after_kill._inner.is_some(),
                "parent failed to acquire Unix named mutex immediately after child SIGKILL"
            );
            drop(acquired_after_kill);

            // Phase 3: same-process cross-thread mutual exclusion (distinct open file descriptions).
            let held_in_parent = acquire_named_mutex(&lock_name, 1_000);
            assert!(held_in_parent._inner.is_some());
            let lock_name_thread = lock_name.clone();
            let sibling_timed_out = std::thread::spawn(move || {
                let g = acquire_named_mutex(&lock_name_thread, 80);
                g._inner.is_none()
            })
            .join()
            .expect("join sibling thread");
            assert!(
                sibling_timed_out,
                "flock must serialize distinct open file descriptions within the same host process"
            );
            drop(held_in_parent);

            let _ = std::fs::remove_file(unix_mutex_lock_path(&lock_name));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_mutex_lock_path_sanitizes_and_disambiguates_names() {
        let temp_dir = std::env::temp_dir();
        let p_win = unix_mutex_lock_path("Local\\MatariMorfGpuProbeMutex");
        let p_slash = unix_mutex_lock_path("Local/MatariMorfGpuProbeMutex");
        let p_traversal = unix_mutex_lock_path("../../etc/passwd");
        let p_empty = unix_mutex_lock_path("");

        for p in [&p_win, &p_slash, &p_traversal, &p_empty] {
            assert_eq!(p.parent(), Some(temp_dir.as_path()));
            let name = p
                .file_name()
                .expect("lock filename")
                .to_str()
                .expect("utf-8 lock filename");
            assert!(name.starts_with("morf-mutex-"));
            assert!(name.ends_with(".lock"));
            assert!(!name.contains(".."));
            assert!(!name.contains('/'));
            assert!(!name.contains('\\'));
        }
        assert_ne!(
            p_win, p_slash,
            "distinct raw names that sanitize identically must still hash to distinct lock paths"
        );
    }

    #[cfg(unix)]
    #[test]
    fn acquire_named_mutex_in_colocates_lock_file_in_sentinel_dir() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "morf-colocated-mutex-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let name = "Local\\MatariMorfGpuProbeMutex";
        let expected = unix_mutex_lock_path_in(Some(&dir), name);
        assert_eq!(expected.parent(), Some(dir.as_path()));

        let guard = acquire_named_mutex_in(Some(&dir), name, 1_000);
        assert!(guard._inner.is_some());
        assert!(
            expected.exists(),
            "lock file must be created inside the requested sentinel directory"
        );
        let dir_thread = dir.clone();
        let blocked = std::thread::spawn(move || {
            let g = acquire_named_mutex_in(Some(&dir_thread), name, 60);
            g._inner.is_none()
        })
        .join()
        .expect("join contender");
        assert!(
            blocked,
            "co-located Unix named mutex must serialize concurrent holders"
        );
        drop(guard);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_symbols_resolves_required_optional_and_reports_missing() {
        linux_symbols! {
            struct SelfProcOk {
                required getpid: unsafe extern "C" fn() -> std::ffi::c_int = "getpid";
                optional missing_fn: unsafe extern "C" fn() = "morf_nonexistent_sym_xyz";
                optional fallback_pid: unsafe extern "C" fn() -> std::ffi::c_int =
                    "morf_nonexistent_sym_xyz" | "getpid";
            }
        }
        linux_symbols! {
            struct SelfProcMissing {
                required _nope: unsafe extern "C" fn() = "morf_nonexistent_required_xyz";
            }
        }
        // SAFETY: `dlopen(NULL, RTLD_LAZY)` opens the main program handle without loading a new DSO.
        let lib = unsafe { linux_sys::dlopen(std::ptr::null(), 1) };
        assert!(!lib.is_null(), "dlopen(NULL) must succeed on Linux");
        let ok = unsafe { SelfProcOk::load(lib) }.expect("getpid must resolve in process");
        assert_eq!(unsafe { (ok.getpid)() }, std::process::id() as i32);
        assert!(ok.missing_fn.is_none());
        let fb = ok.fallback_pid.expect("fallback symbol must resolve");
        assert_eq!(unsafe { fb() }, std::process::id() as i32);

        let err = unsafe { SelfProcMissing::load(lib) }
            .err()
            .expect("missing required symbol must error");
        assert_eq!(
            err,
            WindowError::LibraryUnavailable("morf_nonexistent_required_xyz")
        );
        // Verify `load` did not close `lib` on error: a subsequent lookup still succeeds.
        assert!(unsafe { SelfProcOk::load(lib) }.is_ok());
        unsafe { linux_sys::dlclose(lib) };
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_nested_closes_socket_fd_on_early_errors() {
        use std::io::Read;
        use std::os::fd::IntoRawFd;
        use std::os::unix::net::UnixStream;

        let assert_peer_eof = |mut peer: UnixStream, label: &str| {
            peer.set_read_timeout(Some(std::time::Duration::from_millis(200)))
                .expect("set_read_timeout");
            let mut buf = [0u8; 1];
            assert_eq!(
                peer.read(&mut buf).expect("peer read"),
                0,
                "{label}: nested socket fd leaked instead of closing"
            );
        };

        // 1. `open_wayland_nested` with invalid dimensions closes the transferred fd.
        let (sock, peer) = UnixStream::pair().expect("UnixStream::pair");
        assert_eq!(
            NativeWindow::open_wayland_nested(sock.into_raw_fd(), "tok", 0, 100, "t").unwrap_err(),
            WindowError::InvalidDimensions
        );
        assert_peer_eof(peer, "open_wayland_nested invalid dimensions");

        // 2. `open_with_options(ParentWindow::WaylandNested)` with invalid dimensions closes fd.
        let (sock, peer) = UnixStream::pair().expect("UnixStream::pair");
        assert_eq!(
            NativeWindow::open_with_options(
                ParentWindow::WaylandNested {
                    socket: sock.into_raw_fd(),
                    token: 0,
                },
                0,
                100,
                "t",
                WindowOpenOptions::default(),
            )
            .unwrap_err(),
            WindowError::InvalidDimensions
        );
        assert_peer_eof(peer, "open_with_options WaylandNested invalid dimensions");

        // 3. `open_with_options(ParentWindow::WaylandNested)` with null token closes fd.
        let (sock, peer) = UnixStream::pair().expect("UnixStream::pair");
        assert_eq!(
            NativeWindow::open_with_options(
                ParentWindow::WaylandNested {
                    socket: sock.into_raw_fd(),
                    token: 0,
                },
                100,
                100,
                "t",
                WindowOpenOptions::default(),
            )
            .unwrap_err(),
            WindowError::WindowCreateFailed
        );
        assert_peer_eof(peer, "open_with_options WaylandNested null token");
    }

    #[test]
    fn win32_clipboard_messages_translate_when_text_focused_and_fall_through_otherwise() {
        let release = NativeMods::default();
        let ctrl = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };
        for (msg, expected_ch, expected_code) in [
            (0x0300u32, 'x', crate::keys::PhysicalKey::KeyX),
            (0x0301u32, 'c', crate::keys::PhysicalKey::KeyC),
            (0x0302u32, 'v', crate::keys::PhysicalKey::KeyV),
        ] {
            assert!(
                win32_clipboard_message_events(msg, false, release).is_none(),
                "message 0x{msg:04X} must fall through when no editable field is focused"
            );
            let pair = win32_clipboard_message_events(msg, true, release)
                .expect("message must synthesize Ctrl shortcut when text is focused");
            assert_eq!(
                pair,
                [
                    NativeEvent::KeyDown {
                        key: NativeKey::Char(expected_ch),
                        code: Some(expected_code),
                        text: String::new(),
                        mods: ctrl,
                        repeat: false,
                    },
                    NativeEvent::KeyUp {
                        key: NativeKey::Char(expected_ch),
                        code: Some(expected_code),
                        mods: release,
                    },
                ]
            );
        }
        assert!(win32_clipboard_message_events(0x0100, true, release).is_none());
    }

    #[test]
    fn win32_wake_fairness_enforces_overload_cooldown_and_extends_timer_arm() {
        use std::time::{Duration, Instant};

        let mut fairness = Win32WakeFairness::default();
        let t0 = Instant::now();

        // Within the 8 ms slice budget: no cooldown, invokes immediately.
        fairness.record_invoke_duration(t0, Duration::from_millis(8));
        assert_eq!(fairness.cooldown_remaining_ms(t0), None);
        assert_eq!(
            fairness.decide_before_invoke(t0, false, false),
            Win32WakeDecision::Invoke
        );

        // Over-budget 15 ms frame -> 30 ms cooldown (2x elapsed, capped at 50 ms).
        fairness.record_invoke_duration(t0, Duration::from_millis(15));
        assert_eq!(fairness.cooldown_remaining_ms(t0), Some(30));
        assert_eq!(
            fairness.decide_before_invoke(t0 + Duration::from_millis(5), false, false),
            Win32WakeDecision::Defer(25),
            "passive wake during cooldown must defer for remaining cooldown"
        );
        assert_eq!(
            fairness.next_timer_action(None, EmbeddedWakeOutcome::Active, t0),
            Win32TimerAction::Arm(30),
            "Active timer arm during cooldown must be extended past 16 ms to cooldown duration"
        );
        assert_eq!(
            fairness.decide_before_invoke(t0 + Duration::from_millis(25), false, false),
            Win32WakeDecision::Defer(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
            "remaining cooldown below 16 ms must clamp timer delay to >= 16 ms"
        );

        // Pending local user input bypasses cooldown so typing/clicks stay responsive.
        assert_eq!(
            fairness.decide_before_invoke(t0 + Duration::from_millis(5), true, false),
            Win32WakeDecision::Invoke
        );

        // Once cooldown expires, passive wakes resume normally.
        assert_eq!(
            fairness.decide_before_invoke(t0 + Duration::from_millis(31), false, false),
            Win32WakeDecision::Invoke
        );

        // Severe overload (60 ms) caps cooldown at 50 ms.
        let t1 = t0 + Duration::from_millis(40);
        fairness.record_invoke_duration(t1, Duration::from_millis(60));
        assert_eq!(
            fairness.cooldown_remaining_ms(t1),
            Some(WIN32_MAX_COOLDOWN_MS as u32)
        );
        assert_eq!(
            fairness.next_timer_action(
                Some(WIN32_EMBEDDED_PUMP_DEFAULT_MS),
                EmbeddedWakeOutcome::Active,
                t1
            ),
            Win32TimerAction::Arm(WIN32_MAX_COOLDOWN_MS as u32)
        );
        // Idle still disarms even if cooldown is active.
        assert_eq!(
            fairness.next_timer_action(Some(50), EmbeddedWakeOutcome::Idle, t1),
            Win32TimerAction::Disarm
        );
    }

    #[test]
    fn win32_wake_fairness_yields_to_host_input_with_starvation_cap_and_queue_classification() {
        use std::time::Instant;

        let mut fairness = Win32WakeFairness::default();
        let now = Instant::now();

        // Host key/click queued without local plugin input -> yield up to 2 consecutive times.
        assert_eq!(
            fairness.decide_before_invoke(now, false, true),
            Win32WakeDecision::Defer(WIN32_EMBEDDED_PUMP_DEFAULT_MS)
        );
        assert_eq!(
            fairness.decide_before_invoke(now, false, true),
            Win32WakeDecision::Defer(WIN32_EMBEDDED_PUMP_DEFAULT_MS)
        );
        // 3rd attempt invokes to prevent permanent starvation, resetting the yield counter.
        assert_eq!(
            fairness.decide_before_invoke(now, false, true),
            Win32WakeDecision::Invoke
        );
        assert_eq!(
            fairness.decide_before_invoke(now, false, true),
            Win32WakeDecision::Defer(WIN32_EMBEDDED_PUMP_DEFAULT_MS)
        );

        // Local user input bypasses host-input yield and resets counter.
        assert_eq!(
            fairness.decide_before_invoke(now, true, true),
            Win32WakeDecision::Invoke
        );

        // Queue classification: Expose/PointerMove are passive; KeyDown/PointerDown are urgent.
        let mut q = NativeInputQueue::new();
        assert!(!q.has_user_input());
        q.push(NativeEvent::Expose);
        q.push(NativeEvent::PointerMove(10.0, 20.0, NativeMods::default()));
        assert!(!q.has_user_input());
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            20.0,
            NativeMods::default(),
        ));
        assert!(q.has_user_input());
    }

    #[test]
    fn win32_resolve_wake_outcome_upgrades_idle_when_wake_missed_or_events_pending() {
        use std::time::Duration;

        // Truly idle with no missed wakes and no queued events stays Idle (0 Hz).
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Idle, false, false, false),
            (EmbeddedWakeOutcome::Idle, false)
        );
        // Missed background wake during cb.invoke() -> Idle upgrades to Active timer arm
        // (respecting active cooldown, zero 0 ms WM_MORF_WAKE storm, zero lost wake).
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Idle, true, false, false),
            (EmbeddedWakeOutcome::Active, false)
        );
        // Passive window event (e.g. Expose) queued during cb.invoke() -> Active timer arm.
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Idle, false, true, false),
            (EmbeddedWakeOutcome::Active, false)
        );
        // Urgent user input queued during cb.invoke() -> immediate wake post.
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Idle, false, true, true),
            (EmbeddedWakeOutcome::Idle, true)
        );
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Idle, true, true, true),
            (EmbeddedWakeOutcome::Idle, true)
        );
        // Non-Idle outcomes are preserved unchanged.
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Active, true, true, true),
            (EmbeddedWakeOutcome::Active, false)
        );
        let d = Duration::from_millis(24);
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::ActiveAfter(d), true, false, false),
            (EmbeddedWakeOutcome::ActiveAfter(d), false)
        );
        assert_eq!(
            win32_resolve_wake_outcome(EmbeddedWakeOutcome::Reentrant, true, true, true),
            (EmbeddedWakeOutcome::Reentrant, false)
        );
    }

    #[test]
    fn win32_modal_sizemove_interval_clamps_monitor_refresh_cleanly() {
        assert_eq!(win32_modal_sizemove_interval_ms(60.0), 16);
        assert_eq!(win32_modal_sizemove_interval_ms(120.0), 8);
        assert_eq!(win32_modal_sizemove_interval_ms(144.0), 7);
        assert_eq!(win32_modal_sizemove_interval_ms(360.0), 4);
        assert_eq!(win32_modal_sizemove_interval_ms(30.0), 16);
        assert_eq!(win32_modal_sizemove_interval_ms(0.0), 16);
        assert_eq!(win32_modal_sizemove_interval_ms(f64::NAN), 16);
    }

    #[test]
    fn win32_sync_dpi_change_detects_cross_monitor_moves_without_loops_or_override_clobber() {
        let mut scale = ScaleState::new(1.0);
        // Same DPI -> no event, zero feedback loop.
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(96)), None);
        // Query failure (`None`) or invalid zero reading must NOT snap scale to 1.0 or 0.25.
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(144)), Some(1.5));
        assert_eq!(win32_sync_dpi_change(&mut scale, None), None);
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(0)), None);
        assert_eq!(scale.effective(), 1.5);
        // Subsequent WM_WINDOWPOSCHANGED from resize at the same 144 DPI does not re-emit.
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(144)), None);

        // PMv1 child monitor-drag polling path (when parent drags across monitors without moving
        // the child's parent-relative rect, so WM_WINDOWPOSCHANGED never fires on the child):
        let mut last_mon = 0x1001usize;
        let mut polled = false;
        assert_eq!(
            win32_poll_monitor_dpi(&mut last_mon, 0x1001, &mut scale, false, || {
                polled = true;
                Some(192)
            }),
            (false, None),
            "same monitor with always_check_dpi=false skips DPI query"
        );
        assert!(!polled);
        // Monitor handle changes -> polls DPI and emits ScaleChanged(2.0).
        assert_eq!(
            win32_poll_monitor_dpi(&mut last_mon, 0x2002, &mut scale, false, || Some(192)),
            (true, Some(2.0))
        );
        assert_eq!(last_mon, 0x2002);
        // Failed DPI query on monitor change preserves existing scale instead of snapping to 1.0.
        assert_eq!(
            win32_poll_monitor_dpi(&mut last_mon, 0x3003, &mut scale, true, || None),
            (true, None)
        );
        assert_eq!(scale.effective(), 2.0);
        // Same monitor after a transient `None` (or delayed Windows DPI update): `always_check_dpi`
        // re-polls and emits `ScaleChanged` as soon as DPI updates, while unchanged DPI emits None.
        let mut delayed = ScaleState::new(1.5);
        let mut delayed_mon = 0x4004usize;
        assert_eq!(
            win32_poll_monitor_dpi(&mut delayed_mon, 0x5005, &mut delayed, true, || None),
            (true, None)
        );
        assert_eq!(delayed.effective(), 1.5);
        assert_eq!(
            win32_poll_monitor_dpi(&mut delayed_mon, 0x5005, &mut delayed, true, || Some(192)),
            (false, Some(2.0)),
            "same monitor recovering from None -> Some(192) must emit ScaleChanged(2.0)"
        );
        assert_eq!(
            win32_poll_monitor_dpi(&mut delayed_mon, 0x5005, &mut delayed, true, || Some(192)),
            (false, None),
            "same monitor with unchanged DPI must not re-emit ScaleChanged"
        );
        assert_eq!(
            win32_poll_monitor_dpi(&mut delayed_mon, 0x5005, &mut delayed, true, || Some(120)),
            (false, Some(1.25)),
            "same monitor transitioning old DPI -> new DPI must emit ScaleChanged(1.25)"
        );
        // Null monitor lookup leaves last_monitor intact.
        assert_eq!(
            win32_poll_monitor_dpi(&mut last_mon, 0, &mut scale, false, || Some(96)),
            (false, None)
        );
        assert_eq!(last_mon, 0x3003);

        // Active host DPI override suppresses ScaleChanged while still tracking underlying OS DPI.
        let _ = scale.set_host_override(Some(2.0));
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(192)), None);
        assert_eq!(scale.effective(), 2.0);
        assert_eq!(scale.os(), 2.0);
        assert_eq!(win32_sync_dpi_change(&mut scale, Some(120)), None);
        assert_eq!(scale.os(), 1.25);
        // Clearing host override restores the latest polled OS DPI.
        assert_eq!(scale.set_host_override(None), 1.25);
    }

    #[test]
    fn win32_non_client_dpi_scaling_applies_only_to_top_level_windows() {
        const WS_CHILD: u32 = 0x4000_0000;
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        const WS_POPUP: u32 = 0x8000_0000;
        assert!(win32_should_enable_non_client_dpi_scaling(
            WS_OVERLAPPEDWINDOW
        ));
        assert!(win32_should_enable_non_client_dpi_scaling(WS_POPUP));
        assert!(!win32_should_enable_non_client_dpi_scaling(WS_CHILD));
        assert!(!win32_should_enable_non_client_dpi_scaling(
            win32_embedded_window_styles().0
        ));
    }

    #[test]
    fn win32_altgr_filters_both_ctrl_and_alt_only_on_altgr_layouts() {
        // VkKeyScanExW layout detection: Ctrl+Alt (bits 0x06) indicates an AltGr layout.
        assert!(!win32_vk_key_scan_indicates_altgr(-1));
        assert!(!win32_vk_key_scan_indicates_altgr(0x0041)); // plain 'a'
        assert!(!win32_vk_key_scan_indicates_altgr(0x0141)); // Shift+'a'
        assert!(!win32_vk_key_scan_indicates_altgr(0x0241)); // Ctrl only
        assert!(!win32_vk_key_scan_indicates_altgr(0x0441)); // Alt only
        assert!(win32_vk_key_scan_indicates_altgr(0x065A)); // AltGr+Z -> 'ż' (Polish)
        assert!(win32_vk_key_scan_indicates_altgr(0x075A)); // Shift+AltGr+Z -> 'Ż'

        // AltGr on EU/Polish keyboard: VK_RMENU + synthetic VK_LCONTROL (no VK_RCONTROL).
        // Strips BOTH ctrl and alt so Polish AltGr+Z ('ż') never fires Alt+Z Redo or Ctrl+Z Undo,
        // AltGr+Shift never fires AltShift, and marquee drag never fires Ctrl toggle.
        let altgr = Win32KeyStates {
            ctrl: true,
            lctrl: true,
            alt: true,
            ralt: true,
            has_altgr_layout: true,
            ..Win32KeyStates::default()
        };
        assert!(altgr.is_altgr_active());
        let mods = altgr.to_native_mods();
        assert!(!mods.ctrl, "AltGr must strip synthetic VK_LCONTROL");
        assert!(
            !mods.alt,
            "AltGr must not masquerade as plain Alt (prevents Alt+Z Redo / AltShift misfires)"
        );

        // Mouse messages with AltGr held carry MK_CONTROL (0x0008) due to synthetic VK_LCONTROL:
        // must NOT re-inject ctrl, while still honoring MK_SHIFT (0x0004).
        let mouse_altgr = win32_merge_mouse_mods_from_keys(altgr, 0x0008 | 0x0004);
        assert!(!mouse_altgr.ctrl && !mouse_altgr.alt && mouse_altgr.shift);

        // US English keyboard (has_altgr_layout = false): physical Left Ctrl + Right Alt MUST
        // preserve both ctrl and alt!
        let us_lctrl_ralt = Win32KeyStates {
            ctrl: true,
            lctrl: true,
            alt: true,
            ralt: true,
            has_altgr_layout: false,
            ..Win32KeyStates::default()
        };
        assert!(!us_lctrl_ralt.is_altgr_active());
        let mods = us_lctrl_ralt.to_native_mods();
        assert!(mods.ctrl && mods.alt, "US LCtrl+RAlt must keep ctrl+alt");

        // Real Left Ctrl + Left Alt on an AltGr layout keeps both ctrl and alt.
        let lctrl_lalt = Win32KeyStates {
            ctrl: true,
            lctrl: true,
            alt: true,
            lalt: true,
            has_altgr_layout: true,
            ..Win32KeyStates::default()
        };
        assert!(!lctrl_lalt.is_altgr_active());
        let mods = lctrl_lalt.to_native_mods();
        assert!(mods.ctrl && mods.alt);

        // Physical Right Ctrl + AltGr keeps ctrl+alt because VK_RCONTROL is down.
        let rctrl_altgr = Win32KeyStates {
            ctrl: true,
            lctrl: true,
            rctrl: true,
            alt: true,
            ralt: true,
            has_altgr_layout: true,
            ..Win32KeyStates::default()
        };
        assert!(!rctrl_altgr.is_altgr_active());
        let mods = rctrl_altgr.to_native_mods();
        assert!(mods.ctrl && mods.alt);

        // Plain Left Ctrl keeps ctrl and honors mouse MK_CONTROL.
        let lctrl_only = Win32KeyStates {
            ctrl: true,
            lctrl: true,
            has_altgr_layout: true,
            ..Win32KeyStates::default()
        };
        assert!(lctrl_only.to_native_mods().ctrl);
        assert!(win32_merge_mouse_mods_from_keys(Win32KeyStates::default(), 0x0008).ctrl);

        // Paired synthetic VK_LCONTROL + extended VK_RMENU at same timestamp is detected on down & up.
        let ext_lparam = (1usize << 24) as isize;
        assert!(win32_is_synthetic_altgr_lctrl_pair(
            0x0100, 0x11, 0, 1234, 0x0100, 0x12, ext_lparam, 1234
        ));
        assert!(win32_is_synthetic_altgr_lctrl_pair(
            0x0101, 0x11, 0, 5678, 0x0105, 0x12, ext_lparam, 5678
        ));
        // Different timestamps, non-extended VK_MENU (Left Alt), or extended VK_CONTROL (Right Ctrl) are NOT synthetic pairs.
        assert!(!win32_is_synthetic_altgr_lctrl_pair(
            0x0100, 0x11, 0, 1234, 0x0100, 0x12, ext_lparam, 1235
        ));
        assert!(!win32_is_synthetic_altgr_lctrl_pair(
            0x0100, 0x11, 0, 1234, 0x0100, 0x12, 0, 1234
        ));
        assert!(!win32_is_synthetic_altgr_lctrl_pair(
            0x0100, 0x11, ext_lparam, 1234, 0x0100, 0x12, ext_lparam, 1234
        ));
    }

    #[test]
    fn native_mods_command_matches_os_convention() {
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
        assert!(meta.command_for_os(true));
        assert!(!ctrl.command_for_os(true));
        assert!(ctrl.command_for_os(false));
        assert!(!meta.command_for_os(false));
        assert!(!altgr.command_for_os(true) && !altgr.command_for_os(false));
    }

    #[test]
    fn win32_wake_targets_preserves_parent_across_popup_attach_and_close() {
        let mut targets = Win32WakeTargets::default();
        let parent_hwnd = 0x1001usize;
        let popup_hwnd = 0x2002usize;

        // Embedded parent attaches first -> active target is parent.
        assert_eq!(targets.register(parent_hwnd, true), parent_hwnd);
        // Opening and closing a popup without attaching wake leaves parent intact.
        assert_eq!(targets.unregister(popup_hwnd), parent_hwnd);
        // Attaching popup wake never clobbers the live embedded parent HWND.
        assert_eq!(targets.register(popup_hwnd, false), parent_hwnd);
        // Closing/detaching the popup keeps parent HWND active for WM_MORF_WAKE.
        assert_eq!(targets.unregister(popup_hwnd), parent_hwnd);
        assert_eq!(targets.active(), parent_hwnd);
        // If popup attaches while parent is detached, popup serves wakes until parent re-attaches.
        assert_eq!(targets.unregister(parent_hwnd), 0);
        assert_eq!(targets.register(popup_hwnd, false), popup_hwnd);
        assert_eq!(targets.register(parent_hwnd, true), parent_hwnd);
        assert_eq!(targets.unregister(popup_hwnd), parent_hwnd);
    }

    #[test]
    fn win32_popup_bounds_clamps_decorated_frame_inside_work_area() {
        // 200% high-DPI monitor work area (e.g. 3840x2080 excluding taskbar), non-client frame 32x78.
        let work = (0, 0, 3840, 2080);
        let chrome = (32, 78);
        let editor = (3200, 1600, 600, 400);

        // Popup placed near bottom-right corner must fit completely inside rcWork including frame.
        let b = resolve_win32_popup_bounds(
            (400, 300),
            (200, 150),
            crate::Placement::NearEditor { dx: 300, dy: 250 },
            2.0,
            editor,
            work,
            chrome,
        );
        assert_eq!((b.client_w, b.client_h), (800, 600));
        assert_eq!((b.outer_w, b.outer_h), (832, 678));
        assert!(b.x >= work.0 && b.y >= work.1);
        assert!(
            b.x + b.outer_w as i32 <= work.0 + work.2 as i32,
            "right edge {} exceeded rcWork.right {}",
            b.x + b.outer_w as i32,
            work.0 + work.2 as i32
        );
        assert!(
            b.y + b.outer_h as i32 <= work.1 + work.3 as i32,
            "bottom edge {} exceeded rcWork.bottom {}",
            b.y + b.outer_h as i32,
            work.1 + work.3 as i32
        );

        // Oversized popup shrinks client size so outer decorated bounds still stay within rcWork.
        let full = resolve_win32_popup_bounds(
            (2400, 1400),
            (200, 150),
            crate::Placement::At { x: 100, y: 100 },
            2.0,
            editor,
            work,
            chrome,
        );
        assert_eq!((full.outer_w, full.outer_h), (work.2, work.3));
        assert_eq!((full.x, full.y), (work.0, work.1));
    }

    #[test]
    fn pump_waker_slot_retargets_reopened_pump_and_ignores_stale_clear() {
        use std::sync::atomic::AtomicUsize;

        let slot: PumpWakerSlot<Arc<AtomicUsize>> = PumpWakerSlot::new();
        let pump_a = Arc::new(AtomicUsize::new(0));
        let pump_b = Arc::new(AtomicUsize::new(0));
        let wake_counter = |c: &Arc<AtomicUsize>| {
            c.fetch_add(1, Ordering::SeqCst);
        };

        let tok_a = slot.set(Arc::clone(&pump_a), wake_counter);
        slot.wake_with(wake_counter);
        assert_eq!(pump_a.load(Ordering::SeqCst), 1);

        // Detach pump A, then reopen with pump B: wakes target pump B cleanly.
        assert!(slot.clear_if_token(tok_a, wake_counter));
        slot.wake_with(wake_counter);
        assert_eq!(pump_a.load(Ordering::SeqCst), 1);

        let tok_b = slot.set(Arc::clone(&pump_b), wake_counter);
        // The wake emitted while detached replays onto pump B on attach.
        assert_eq!(pump_b.load(Ordering::SeqCst), 1);
        // Stale pump A teardown must NOT clear pump B.
        assert!(!slot.clear_if_token(tok_a, wake_counter));
        slot.wake_with(wake_counter);
        assert_eq!(pump_b.load(Ordering::SeqCst), 2);
        assert_eq!(pump_a.load(Ordering::SeqCst), 1);

        // Matching token clears pump B cleanly.
        assert!(slot.clear_if_token(tok_b, wake_counter));
        slot.wake_with(wake_counter);
        assert_eq!(pump_b.load(Ordering::SeqCst), 2);

        // Unconditional detach clears any active pump and suppresses pending wakes.
        let _tok_c = slot.set(Arc::clone(&pump_b), wake_counter);
        slot.clear_all();
        slot.wake_with(wake_counter);
        assert_eq!(pump_b.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn pump_waker_slot_delivers_both_wakes_under_two_waker_contention() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        let slot = Arc::new(PumpWakerSlot::<Arc<AtomicUsize>>::new());
        let wakes = Arc::new(AtomicUsize::new(0));
        let _tok = slot.set(Arc::clone(&wakes), |c| {
            c.fetch_add(1, Ordering::SeqCst);
        });

        let a_inside = Arc::new(Barrier::new(2));
        let b_returned = Arc::new(Barrier::new(2));

        let slot_a = Arc::clone(&slot);
        let a_inside_t = Arc::clone(&a_inside);
        let b_returned_t = Arc::clone(&b_returned);
        let thread_a = std::thread::spawn(move || {
            let mut first = true;
            slot_a.wake_with(|c| {
                c.fetch_add(1, Ordering::SeqCst);
                if first {
                    first = false;
                    // Signal Thread B to contend while we still hold the slot mutex.
                    a_inside_t.wait();
                    // Wait until Thread B has set `pending_wake`, failed `try_lock`, and returned.
                    b_returned_t.wait();
                }
            });
        });

        // Wait until Thread A is inside `wake_fn` holding `inner` lock.
        a_inside.wait();
        // Contending wake: sets `pending_wake = true`, fails `try_lock`, returns immediately.
        slot.wake_with(|c| {
            c.fetch_add(1, Ordering::SeqCst);
        });
        b_returned.wait();
        thread_a.join().expect("thread A joined");

        // Thread A must replay Thread B's wake after unlocking so neither wake is lost.
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn native_input_queue_preserves_drag_excursion_envelope_across_coalescing() {
        let m0 = NativeMods::default();
        let mut q = NativeInputQueue::new();

        // 1. Out-and-back drag within one drain preserves peak (50, 10) + latest (10, 10).
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerMove(25.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(50.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(30.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(10.0, 10.0, m0));
        q.push(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));

        let mut drained = Vec::new();
        q.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![
                NativeEvent::PointerDown(NativeButton::Primary, 10.0, 10.0, m0),
                NativeEvent::PointerMove(50.0, 10.0, m0),
                NativeEvent::PointerMove(10.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Primary, 10.0, 10.0, m0),
            ],
            "out-and-back drag must retain bounded 2-point [peak, latest] excursion envelope"
        );

        // 2. Multi-tick drag: PointerDown drained in tick 1, out-and-back drag in tick 2.
        drained.clear();
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        q.drain_into(&mut drained);
        drained.clear();
        q.push(NativeEvent::PointerMove(40.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(60.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(10.0, 10.0, m0));
        q.push(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        q.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![
                NativeEvent::PointerMove(60.0, 10.0, m0),
                NativeEvent::PointerMove(10.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Primary, 10.0, 10.0, m0),
            ],
            "multi-tick held drag must still preserve peak excursion across drains"
        );

        // 3. Multi-button drag: hold Secondary at (0,10), press Primary at (100,10), coalesce
        //    (90,10) -> (100,10) -> excursion (90,10) MUST be preserved relative to Primary's press.
        drained.clear();
        q.push(NativeEvent::PointerDown(
            NativeButton::Secondary,
            0.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            100.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerMove(90.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(100.0, 10.0, m0));
        q.push(NativeEvent::PointerUp(
            NativeButton::Primary,
            100.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerUp(
            NativeButton::Secondary,
            100.0,
            10.0,
            m0,
        ));
        q.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![
                NativeEvent::PointerDown(NativeButton::Secondary, 0.0, 10.0, m0),
                NativeEvent::PointerDown(NativeButton::Primary, 100.0, 10.0, m0),
                NativeEvent::PointerMove(90.0, 10.0, m0),
                NativeEvent::PointerMove(100.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Primary, 100.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Secondary, 100.0, 10.0, m0),
            ],
            "multi-button press must re-anchor excursion origin to the new button press"
        );

        // 3b. Reverse multi-button drag: hold Primary at (10,10), press Secondary at (13,10),
        //     coalesce (15,10) -> (10,10) -> (15,10) MUST be preserved relative to Primary's
        //     origin even though dist((15,10),(13,10))=2 < dist((10,10),(13,10))=3.
        drained.clear();
        q.push(NativeEvent::PointerDown(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerDown(
            NativeButton::Secondary,
            13.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerMove(15.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(10.0, 10.0, m0));
        q.push(NativeEvent::PointerUp(
            NativeButton::Primary,
            10.0,
            10.0,
            m0,
        ));
        q.push(NativeEvent::PointerUp(
            NativeButton::Secondary,
            10.0,
            10.0,
            m0,
        ));
        q.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![
                NativeEvent::PointerDown(NativeButton::Primary, 10.0, 10.0, m0),
                NativeEvent::PointerDown(NativeButton::Secondary, 13.0, 10.0, m0),
                NativeEvent::PointerMove(15.0, 10.0, m0),
                NativeEvent::PointerMove(10.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Primary, 10.0, 10.0, m0),
                NativeEvent::PointerUp(NativeButton::Secondary, 10.0, 10.0, m0),
            ],
            "multi-button drag must preserve excursion relative to EVERY held button origin"
        );

        // 4. Pure hover (no button held) still collapses to a single latest PointerMove.
        drained.clear();
        q.push(NativeEvent::PointerMove(50.0, 10.0, m0));
        q.push(NativeEvent::PointerMove(10.0, 10.0, m0));
        q.drain_into(&mut drained);
        assert_eq!(drained, vec![NativeEvent::PointerMove(10.0, 10.0, m0)]);
    }

    #[test]
    fn cpu_alpha_premultiplication_preserves_opaque_and_converts_translucent_accurately() {
        // CoreGraphics kCGImageAlphaPremultipliedLast MUST be 1 (NOT 3 = kCGImageAlphaLast).
        assert_eq!(CG_IMAGE_ALPHA_PREMULTIPLIED_LAST, 1);
        assert_ne!(CG_IMAGE_ALPHA_PREMULTIPLIED_LAST, 3);

        let straight = [
            255, 0, 0, 255, // opaque red
            255, 0, 0, 128, // half-alpha red
            0, 0, 0, 0, // transparent black
            255, 128, 64, 0, // transparent non-zero straight RGB
        ];
        let premul_rgba = rgba8_to_premul_rgba8(&straight, CpuAlphaMode::Straight);
        assert_eq!(
            premul_rgba,
            vec![
                255, 0, 0, 255, // zero drift on opaque
                128, 0, 0, 128, // exact half-alpha red
                0, 0, 0, 0, // transparent
                0, 0, 0, 0, // zeroed RGB when a == 0
            ]
        );
        // Already-premultiplied buffers must not be double-premultiplied.
        assert_eq!(
            rgba8_to_premul_rgba8(&premul_rgba, CpuAlphaMode::Premultiplied),
            premul_rgba
        );

        // Alpha-aware BGRA surfaces (Wayland ARGB8888, X11 depth-32) premultiply translucent pixels.
        let mut bgra_alpha = Vec::new();
        rgba8_to_bgra8_for_surface(
            &straight,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
            &mut bgra_alpha,
        );
        assert_eq!(
            bgra_alpha,
            vec![
                0, 0, 255, 255, // opaque red in BGRA
                0, 0, 128, 128, // half-alpha red premultiplied in BGRA
                0, 0, 0, 0, // transparent
                0, 0, 0, 0, // transparent
            ]
        );
        let mut bgra_premul = Vec::new();
        rgba8_to_premul_bgra8(&premul_rgba, CpuAlphaMode::Premultiplied, &mut bgra_premul);
        assert_eq!(bgra_premul, bgra_alpha);

        // Opaque/alpha-ignoring BGRA surfaces (Win32 StretchDIBits SRCCOPY, X11 depth-24) MUST
        // preserve straight RGB channels without darkening translucent pixels against black.
        let mut bgra_opaque = Vec::new();
        rgba8_to_bgra8_for_surface(
            &straight,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::Opaque,
            &mut bgra_opaque,
        );
        assert_eq!(
            bgra_opaque,
            vec![
                0, 0, 255, 255, // opaque red preserved
                0, 0, 255,
                128, // half-alpha red preserves straight R=255 (no black darkening)
                0, 0, 0, 0, // transparent black
                64, 128, 255, 0, // straight RGB preserved untouched on opaque sink
            ]
        );
    }

    #[test]
    fn surface_visibility_snapshot_normalizes_hidpi_logical_view_and_physical_drawable() {
        let mut win = NativeWindow::open(ParentWindow::Headless, 4, 4, "hidpi")
            .expect("open headless window");
        win.set_scale(2.0);
        let snap = win
            .surface_visibility_snapshot()
            .expect("headless snapshot available");
        assert!(!snap.view_hidden);
        assert!(snap.has_window);
        assert_eq!(snap.view_w, 2);
        assert_eq!(snap.view_h, 2);
        assert_eq!(snap.layer_w, 2);
        assert_eq!(snap.layer_h, 2);
        assert_eq!(snap.drawable_w, 4);
        assert_eq!(snap.drawable_h, 4);

        win.set_scale(1.5);
        win.resize_logical(100, 80);
        let snap2 = win
            .surface_visibility_snapshot()
            .expect("resized headless snapshot");
        assert_eq!(snap2.view_w, 100);
        assert_eq!(snap2.view_h, 80);
        assert_eq!(snap2.drawable_w, 150);
        assert_eq!(snap2.drawable_h, 120);
    }

    #[test]
    fn clipboard_job_drop_detaches_blocked_worker_without_blocking() {
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (_res_tx, res_rx) = std::sync::mpsc::channel::<ClipboardReadResult>();
        let worker = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let _ = unblock_rx.recv();
        });
        started_rx.recv().expect("worker started");
        let job = ClipboardJob::from_result_receiver_with_worker(res_rx, worker);
        let t0 = std::time::Instant::now();
        drop(job);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "dropping a stalled ClipboardJob must detach without blocking the UI thread (took {elapsed:?})"
        );
        // Cleanly release the detached worker so the test leaks no thread.
        let _ = unblock_tx.send(());
    }

    #[test]
    fn cpu_damage_clipper_clamps_coalesces_and_falls_back_to_full() {
        // None / empty slice -> Full (safe full-frame upload).
        assert_eq!(normalize_cpu_damage(200, 100, None), CpuDamagePlan::Full);
        assert_eq!(
            normalize_cpu_damage(200, 100, Some(&[])),
            CpuDamagePlan::Full
        );

        // Non-empty slice where every rect is zero-area or out of bounds -> Empty.
        assert_eq!(
            normalize_cpu_damage(
                200,
                100,
                Some(&[[0, 0, 0, 10], [200, 10, 20, 20], [10, 100, 10, 10]])
            ),
            CpuDamagePlan::Empty
        );

        // Out-of-bounds clamping + overlapping/edge-touching coalescing.
        assert_eq!(
            normalize_cpu_damage(
                200,
                100,
                Some(&[
                    [190, 90, 50, 50], // clipped to [190, 90, 10, 10]
                    [10, 10, 20, 20],
                    [20, 10, 20, 20], // overlaps [10, 10, 20, 20] -> [10, 10, 30, 20]
                    [10, 30, 30, 10], // touches bottom edge -> [10, 10, 30, 30]
                    [15, 15, 5, 5],   // contained -> dropped
                ])
            ),
            CpuDamagePlan::Rects(vec![[190, 90, 10, 10], [10, 10, 30, 30]])
        );

        // > 75% damaged surface area -> Full fallback (100x100 = 10_000 px, 7600 > 7500).
        assert_eq!(
            normalize_cpu_damage(100, 100, Some(&[[0, 0, 100, 76]])),
            CpuDamagePlan::Full
        );
        // Exactly 75% stays partial.
        assert_eq!(
            normalize_cpu_damage(100, 100, Some(&[[0, 0, 100, 75]])),
            CpuDamagePlan::Rects(vec![[0, 0, 100, 75]])
        );

        // Exceeding CPU_DAMAGE_MAX_RECTS disjoint rects -> Full fallback.
        let many: Vec<[u32; 4]> = (0..=CPU_DAMAGE_MAX_RECTS as u32)
            .map(|i| [i * 4, 0, 2, 2])
            .collect();
        assert_eq!(
            normalize_cpu_damage(200, 200, Some(&many)),
            CpuDamagePlan::Full
        );
    }

    #[test]
    fn cpu_slot_damage_tracker_multi_slot_buffer_age_produces_bit_exact_parity() {
        let (w, h) = (64u32, 48u32);
        let total_bytes = (w * h * 4) as usize;
        let mut tracker = CpuSlotDamageTracker::<3>::new();
        let mut slots = [
            vec![0xAAu8; total_bytes],
            vec![0xBBu8; total_bytes],
            vec![0xCCu8; total_bytes],
        ];
        let mut rgba = vec![0u8; total_bytes];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                rgba[off] = (x * 3) as u8;
                rgba[off + 1] = (y * 5) as u8;
                rgba[off + 2] = ((x ^ y) * 7) as u8;
                rgba[off + 3] = if (x + y) % 5 == 0 { 128 } else { 255 };
            }
        }

        let paint_rect = |buf: &mut [u8], r: [u32; 4], color: [u8; 4]| {
            for y in r[1]..(r[1] + r[3]) {
                for x in r[0]..(r[0] + r[2]) {
                    let off = ((y * w + x) * 4) as usize;
                    buf[off..off + 4].copy_from_slice(&color);
                }
            }
        };

        let mut expected_bgra = Vec::new();
        // Frame 1 into slot 0 (first frame -> forced Full).
        let (copy1, surf1) =
            tracker.plan_slot(0, w, h, CpuAlphaMode::Straight, Some(&[[4, 4, 8, 8]]));
        assert_eq!(copy1, CpuDamagePlan::Full);
        assert_eq!(surf1, CpuDamagePlan::Full);
        rgba8_to_bgra8_for_surface_plan(
            &rgba,
            (w, h),
            &mut slots[0],
            (w * 4) as usize,
            &copy1,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
        );
        tracker.mark_presented(0, w, h, CpuAlphaMode::Straight, &surf1);
        rgba8_to_premul_bgra8(&rgba, CpuAlphaMode::Straight, &mut expected_bgra);
        assert_eq!(slots[0], expected_bgra);

        // Frame 2 into slot 1 (uninitialized slot -> copy Full, surface damage = R2).
        let r2 = [8, 8, 12, 10];
        paint_rect(&mut rgba, r2, [200, 40, 20, 200]);
        let (copy2, surf2) = tracker.plan_slot(1, w, h, CpuAlphaMode::Straight, Some(&[r2]));
        assert_eq!(copy2, CpuDamagePlan::Full);
        assert_eq!(surf2, CpuDamagePlan::Rects(vec![r2]));
        rgba8_to_bgra8_for_surface_plan(
            &rgba,
            (w, h),
            &mut slots[1],
            (w * 4) as usize,
            &copy2,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
        );
        tracker.mark_presented(1, w, h, CpuAlphaMode::Straight, &surf2);
        rgba8_to_premul_bgra8(&rgba, CpuAlphaMode::Straight, &mut expected_bgra);
        assert_eq!(slots[1], expected_bgra);

        // Frame 3 reuses slot 0 (buffer age 2): must copy union(R2, R3), surface damage = R3 only!
        let r3 = [36, 20, 10, 12];
        paint_rect(&mut rgba, r3, [20, 180, 90, 255]);
        let (copy3, surf3) = tracker.plan_slot(0, w, h, CpuAlphaMode::Straight, Some(&[r3]));
        assert_eq!(copy3, CpuDamagePlan::Rects(vec![r2, r3]));
        assert_eq!(surf3, CpuDamagePlan::Rects(vec![r3]));
        let converted = rgba8_to_bgra8_for_surface_plan(
            &rgba,
            (w, h),
            &mut slots[0],
            (w * 4) as usize,
            &copy3,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
        );
        assert_eq!(converted, (12 * 10) + (10 * 12));
        tracker.mark_presented(0, w, h, CpuAlphaMode::Straight, &surf3);
        rgba8_to_premul_bgra8(&rgba, CpuAlphaMode::Straight, &mut expected_bgra);
        assert_eq!(
            slots[0], expected_bgra,
            "buffer-age slot 0 must match full frame bit-for-bit"
        );

        // Frame 4 into slot 2 (uninitialized 3rd slot -> copy Full, surface damage = R4).
        let r4 = [2, 30, 8, 8];
        paint_rect(&mut rgba, r4, [90, 50, 240, 150]);
        let (copy4, surf4) = tracker.plan_slot(2, w, h, CpuAlphaMode::Straight, Some(&[r4]));
        assert_eq!(copy4, CpuDamagePlan::Full);
        assert_eq!(surf4, CpuDamagePlan::Rects(vec![r4]));
        rgba8_to_bgra8_for_surface_plan(
            &rgba,
            (w, h),
            &mut slots[2],
            (w * 4) as usize,
            &copy4,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
        );
        tracker.mark_presented(2, w, h, CpuAlphaMode::Straight, &surf4);

        // Frame 5 reuses slot 1 (buffer age 3: missed R3 and R4, now R5): must copy union(R3, R4, R5)!
        let r5 = [48, 4, 6, 6];
        paint_rect(&mut rgba, r5, [255, 255, 10, 255]);
        let (copy5, surf5) = tracker.plan_slot(1, w, h, CpuAlphaMode::Straight, Some(&[r5]));
        assert_eq!(copy5, CpuDamagePlan::Rects(vec![r3, r4, r5]));
        assert_eq!(surf5, CpuDamagePlan::Rects(vec![r5]));
        rgba8_to_bgra8_for_surface_plan(
            &rgba,
            (w, h),
            &mut slots[1],
            (w * 4) as usize,
            &copy5,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::AlphaAware,
        );
        tracker.mark_presented(1, w, h, CpuAlphaMode::Straight, &surf5);
        rgba8_to_premul_bgra8(&rgba, CpuAlphaMode::Straight, &mut expected_bgra);
        assert_eq!(
            slots[1], expected_bgra,
            "buffer-age slot 1 must match full frame bit-for-bit"
        );

        // Alpha-mode transition forces Full copy on reused slot.
        let (copy_alpha, _) = tracker.plan_slot(1, w, h, CpuAlphaMode::Premultiplied, Some(&[r5]));
        assert_eq!(copy_alpha, CpuDamagePlan::Full);
    }

    #[test]
    fn partial_rect_conversion_handles_padded_stride_and_win32_dib_subrect_math() {
        let (w, h) = (8u32, 6u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for i in 0..(w * h) as usize {
            rgba[i * 4] = (i * 7) as u8;
            rgba[i * 4 + 1] = (i * 11) as u8;
            rgba[i * 4 + 2] = (i * 13) as u8;
            rgba[i * 4 + 3] = 200;
        }
        // Padded row stride (e.g. 40 bytes per row vs 32 tight).
        let stride = 40usize;
        let mut padded_dst = vec![0x55u8; stride * (h as usize)];
        let rect = [2, 1, 4, 3];
        let px = rgba8_to_bgra8_for_surface_rect(
            &rgba,
            (w, h),
            &mut padded_dst,
            stride,
            rect,
            CpuAlphaMode::Straight,
            CpuSurfaceAlpha::Opaque,
        );
        assert_eq!(px, 12);
        for row in 0..h {
            for col in 0..w {
                let d_off = (row as usize) * stride + (col as usize) * 4;
                let s_off = ((row * w + col) * 4) as usize;
                let inside = (2..6).contains(&col) && (1..4).contains(&row);
                if inside {
                    assert_eq!(
                        &padded_dst[d_off..d_off + 4],
                        &[
                            rgba[s_off + 2],
                            rgba[s_off + 1],
                            rgba[s_off],
                            rgba[s_off + 3]
                        ]
                    );
                } else {
                    assert_eq!(&padded_dst[d_off..d_off + 4], &[0x55; 4]);
                }
            }
            // Padding bytes at end of row remain untouched.
            let pad_off = (row as usize) * stride + (w as usize) * 4;
            assert_eq!(&padded_dst[pad_off..pad_off + 8], &[0x55; 8]);
        }

        // Win32 top-down DIB subrect math: ySrc == 0, biHeight == -(rh), byte_offset == ry * w * 4.
        let sub = win32_dib_subrect_params(1920, 1080, [100, 200, 32, 48]).expect("valid subrect");
        assert_eq!(sub.byte_offset, 200 * 1920 * 4);
        assert_eq!(sub.bmi_width, 1920);
        assert_eq!(sub.bmi_height, -48);
        assert_eq!(sub.dest_x, 100);
        assert_eq!(sub.dest_y, 200);
        assert_eq!(sub.src_x, 100);
        assert_eq!(sub.src_y, 0);
        assert_eq!(sub.width, 32);
        assert_eq!(sub.height, 48);

        // Edge clipping and out-of-bounds rejection.
        let edge = win32_dib_subrect_params(100, 50, [90, 45, 30, 30]).expect("clipped subrect");
        assert_eq!(
            (edge.dest_x, edge.dest_y, edge.width, edge.height),
            (90, 45, 10, 5)
        );
        assert_eq!(edge.bmi_height, -5);
        assert_eq!(edge.byte_offset, 45 * 100 * 4);
        assert!(win32_dib_subrect_params(100, 50, [100, 0, 10, 10]).is_none());
        assert!(win32_dib_subrect_params(100, 50, [0, 0, 0, 10]).is_none());
    }
}
