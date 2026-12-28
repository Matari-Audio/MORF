#![forbid(unsafe_code)]
//! Plugin-owned floating windows, backdrop capabilities, work-area clamping, and user-intent proofs
//! matching `frameworks/moose/docs/specs/2026-12-02-plugin-floating-windows.md`.

use std::num::NonZeroU32;

/// Upper bound of plugin windows per editor.
pub const MAX_PLUGIN_WINDOWS: usize = 8;

/// Fallback logical work area when the OS/compositor does not report one (4K @ 1x).
pub const FALLBACK_WORK_AREA: (u32, u32) = (3840, 2160);

/// Proof that a window request comes from a user input event (pointer press/release or key down).
/// Carries the Wayland input serial and X11 server timestamp. Neither `Clone` nor `Copy`.
#[derive(Debug, PartialEq, Eq)]
pub struct UserIntent {
    serial: u32,
    time_ms: u32,
}

impl UserIntent {
    #[must_use]
    pub const fn from_input(serial: u32, time_ms: u32) -> Self {
        Self { serial, time_ms }
    }
    #[must_use]
    pub const fn serial(&self) -> u32 {
        self.serial
    }
    #[must_use]
    pub const fn time_ms(&self) -> u32 {
        self.time_ms
    }
}

/// See-through level for top-level windows, ordered: `Opaque < Translucent < Frosted`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Backdrop {
    #[default]
    Opaque,
    Translucent,
    Frosted,
}

/// What the platform under the open editor grants to plugin windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WindowCaps {
    pub windows: bool,
    pub transient: bool,
    pub positioning: bool,
    pub backdrop: Backdrop,
}

impl Backdrop {
    /// Granted backdrop: `min(requested, caps.backdrop)`.
    #[must_use]
    pub const fn grant(requested: Self, caps: WindowCaps) -> Self {
        match (requested, caps.backdrop) {
            (Self::Opaque, _) | (_, Self::Opaque) => Self::Opaque,
            (Self::Translucent, _) | (_, Self::Translucent) => Self::Translucent,
            (Self::Frosted, Self::Frosted) => Self::Frosted,
        }
    }
}

/// Identifier for an open plugin-owned top-level window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub NonZeroU32);

impl WindowId {
    #[must_use]
    pub const fn new(raw: u32) -> Option<Self> {
        match NonZeroU32::new(raw) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Initial placement for a plugin window (ignored when `WindowCaps::positioning` is false).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    NearEditor { dx: i32, dy: i32 },
    Centered,
    At { x: i32, y: i32 },
}

/// Semantic role of a plugin-owned top-level floating window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FloatingWindowRole {
    /// Generic floating popup, utility, or modal window.
    #[default]
    Popup,
    /// Settings or preferences window.
    Settings,
    /// About or version information window.
    About,
    /// Diagnostics inspection window.
    Diagnostics,
    /// License or activation window.
    License,
    /// Inspector or tool utility window.
    Inspector,
}

/// Parameters for opening a plugin-owned top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowRequest {
    pub title: String,
    pub size: (u32, u32),
    pub min_size: (u32, u32),
    pub resizable: bool,
    pub backdrop: Backdrop,
    pub placement: Placement,
    pub focus: bool,
}

impl WindowRequest {
    pub(crate) fn popup_size(&self, work: Option<(i32, i32, u32, u32)>) -> (u32, u32) {
        clamp_size_to_bounds(
            self.size,
            self.min_size,
            None,
            work.map(|(_, _, w, h)| (w, h)),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn popup_rect(
        &self,
        editor: (i32, i32, u32, u32),
        work: (i32, i32, u32, u32),
    ) -> (i32, i32, u32, u32) {
        let size = self.popup_size(Some(work));
        let (x, y) = resolve_placement(self.placement, size, editor, work);
        (x, y, size.0, size.1)
    }
}

pub(crate) fn physical_size((w, h): (u32, u32), scale: f64) -> (u32, u32) {
    let px = |n: u32| (f64::from(n.max(1)) * scale).round().max(1.0) as u32;
    (px(w), px(h))
}

/// Receipt returned when a plugin window opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedWindow {
    pub id: WindowId,
    pub backdrop: Backdrop,
}

/// Reason a plugin window request was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRefused {
    Unsupported,
    Limit,
    Platform,
}

/// Lifecycle and geometry events delivered to the view for each plugin window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginWindowEvent {
    Closed(WindowId),
    Moved(WindowId, i32, i32),
    Resized(WindowId, u32, u32),
    Focus(WindowId, bool),
}

/// Editor-thread handle to plugin-owned top-level windows (plain `T`, never `Send`).
pub trait PluginWindows {
    fn caps(&self) -> WindowCaps;
    fn open(
        &mut self,
        request: WindowRequest,
        intent: UserIntent,
    ) -> Result<OpenedWindow, WindowRefused>;
    fn close(&mut self, id: WindowId);
    fn focus(&mut self, id: WindowId, intent: UserIntent) -> bool;
    fn set_title(&mut self, id: WindowId, title: &str);
    fn is_open(&self, id: WindowId) -> bool;
}

/// Clamps logical `size` into `[min, upper]` where `upper = min(work_area, max_size).max(min)`.
/// `min` wins when a monitor's work area is smaller than the declared minimum.
#[must_use]
pub fn clamp_size_to_bounds(
    size: (u32, u32),
    min: (u32, u32),
    max: Option<(u32, u32)>,
    work: Option<(u32, u32)>,
) -> (u32, u32) {
    let (min_w, min_h) = (min.0.max(1), min.1.max(1));
    let (mut hi_w, mut hi_h) = work
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or(FALLBACK_WORK_AREA);
    if let Some((mw, mh)) = max.filter(|&(w, h)| w > 0 && h > 0) {
        (hi_w, hi_h) = (hi_w.min(mw), hi_h.min(mh));
    }
    let (hi_w, hi_h) = (hi_w.max(min_w), hi_h.max(min_h));
    (size.0.clamp(min_w, hi_w), size.1.clamp(min_h, hi_h))
}

/// Resolves logical `(x, y)` for `placement` relative to `editor` (`(x, y, w, h)`) and clamps into `work` (`(x, y, w, h)`).
#[must_use]
pub fn resolve_placement(
    placement: Placement,
    size: (u32, u32),
    editor: (i32, i32, u32, u32),
    work: (i32, i32, u32, u32),
) -> (i32, i32) {
    let (mut x, mut y) = match placement {
        Placement::NearEditor { dx, dy } => {
            (editor.0.saturating_add(dx), editor.1.saturating_add(dy))
        }
        Placement::Centered => (
            editor
                .0
                .saturating_add((editor.2 as i32 - size.0 as i32) / 2),
            editor
                .1
                .saturating_add((editor.3 as i32 - size.1 as i32) / 2),
        ),
        Placement::At { x, y } => (x, y),
    };
    let max_x = work
        .0
        .saturating_add(i32::try_from(work.2.saturating_sub(size.0)).unwrap_or(i32::MAX));
    let max_y = work
        .1
        .saturating_add(i32::try_from(work.3.saturating_sub(size.1)).unwrap_or(i32::MAX));
    x = x.clamp(work.0, max_x);
    y = y.clamp(work.1, max_y);
    (x, y)
}
