#![deny(unsafe_code)]
//! `morf-os`: Zero-dependency, zero-`winit` desktop windowing, DAW child-view embedding
//! (`RawParentHandle` for VST3/CLAP/AU/AAX), escaping OS popovers, 0 Hz push-driven
//! `IdleScheduler`, DAW-safe `KeyboardPolicy`, and `DragSession`.

mod access;
pub mod dnd;
pub mod external;
pub mod floating;
pub mod keys;
#[allow(unsafe_code)]
pub mod native_window;
mod prefs;
pub use access::AccessNode;
pub use keys::{FieldClaim, KeyClaims, PhysicalKey};
pub use prefs::{prefers_high_contrast, prefers_reduced_motion, under_wine};

/// Desktop edge-docking configuration types shared across all OS window backends.
pub mod shell {
    /// Minimum dock strip thickness in logical points (`100..=1024`).
    pub const MIN_DOCK_THICKNESS_PX: u32 = 100;
    /// Maximum dock strip thickness in logical points (`100..=1024`).
    pub const MAX_DOCK_THICKNESS_PX: u32 = 1024;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DockEdge {
        Top,
        Bottom,
        Left,
        Right,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DockOptions {
        pub edge: DockEdge,
        /// Requested dock strip thickness in logical points (scaled by monitor DPI on physical backends).
        pub thickness_px: u32,
        pub output: Option<String>,
        pub namespace: Option<String>,
    }

    impl DockOptions {
        #[must_use]
        pub fn new(edge: DockEdge, thickness_px: u32, output: Option<String>) -> Self {
            Self {
                edge,
                thickness_px: thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX),
                output,
                namespace: None,
            }
        }

        #[must_use]
        pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
            self.namespace = Some(namespace.into());
            self
        }
    }
}

pub use floating::{
    Backdrop, FALLBACK_WORK_AREA, MAX_PLUGIN_WINDOWS, OpenedWindow, Placement, PluginWindowEvent,
    PluginWindows, UserIntent, WindowCaps, WindowId, WindowRefused, WindowRequest,
    clamp_size_to_bounds, resolve_placement,
};
pub use native_window::{
    EmbeddedWakeOutcome, MainThreadError, MainThreadPump, MainThreadStep, MainThreadWaker,
    NamedMutexGuard, NativeEvent, NativeImeEvent, NativeInputEvent, NativeInputQueue, NativeKey,
    NativeMods, NativeWindow, ParentWindow, RawSurfaceHandle, TopLevelKind, WaitWake, WakeHandle,
    WindowError, WindowOpenOptions, WindowResizeLimits, acquire_named_mutex,
    dispatch_on_main_thread, dock_outputs, is_macos_main_thread, run_on_main_thread,
};
#[cfg(target_os = "linux")]
pub use native_window::{EventFdMux, probe_linux_display_libs};
pub use shell::{DockEdge, DockOptions};

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WidgetId(pub u64);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalPoint {
    pub x: f32,
    pub y: f32,
}
impl LogicalPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalSize {
    pub width: f32,
    pub height: f32,
}
impl LogicalSize {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhysicalSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
impl LogicalRect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub const fn size(self) -> LogicalSize {
        LogicalSize::new(self.width, self.height)
    }
    pub fn right(self) -> f32 {
        self.x + self.width
    }
    pub fn bottom(self) -> f32 {
        self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleFactor(f32);
impl ScaleFactor {
    pub fn new(v: f32) -> Result<Self, OsError> {
        if !v.is_finite() || !(0.5..=8.0).contains(&v) {
            Err(OsError::InvalidScaleFactor)
        } else {
            Ok(Self(v))
        }
    }
    pub const fn one() -> Self {
        Self(1.0)
    }
    pub const fn get(self) -> f32 {
        self.0
    }
    pub fn to_wayland_120(self) -> u32 {
        (self.0 * 120.0).round().max(60.0) as u32
    }
    pub fn to_physical_size(self, l: LogicalSize) -> PhysicalSize {
        PhysicalSize {
            width: (l.width.max(0.0) * self.0).round() as u32,
            height: (l.height.max(0.0) * self.0).round() as u32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesktopProtocol {
    MacOsCocoa,
    WindowsWin32DComp,
    LinuxWayland,
    LinuxX11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PluginFormat {
    Vst3,
    Clap,
    Au,
    Aax,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawParentHandle {
    NsView(usize),
    Hwnd(usize),
    XcbWindow { window: u32, visual_id: u32 },
    WaylandSubsurface(usize),
}

impl RawParentHandle {
    pub const fn protocol(self) -> DesktopProtocol {
        match self {
            Self::NsView(_) => DesktopProtocol::MacOsCocoa,
            Self::Hwnd(_) => DesktopProtocol::WindowsWin32DComp,
            Self::XcbWindow { .. } => DesktopProtocol::LinuxX11,
            Self::WaylandSubsurface(_) => DesktopProtocol::LinuxWayland,
        }
    }
    pub const fn is_valid(self) -> bool {
        match self {
            Self::NsView(p) | Self::Hwnd(p) | Self::WaylandSubsurface(p) => p != 0,
            Self::XcbWindow { window, .. } => window != 0,
        }
    }
    pub const fn supports_format(self, format: PluginFormat) -> bool {
        matches!(
            (self, format),
            (_, PluginFormat::Vst3 | PluginFormat::Clap)
                | (Self::NsView(_), PluginFormat::Au | PluginFormat::Aax)
                | (Self::Hwnd(_), PluginFormat::Aax)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsError {
    InvalidParentHandle,
    ProtocolMismatch {
        expected: DesktopProtocol,
        found: DesktopProtocol,
    },
    UnsupportedPluginFormat {
        protocol: DesktopProtocol,
        format: PluginFormat,
    },
    InvalidScaleFactor,
    UnknownSurface(SurfaceId),
}
impl fmt::Display for OsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for OsError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverPlacement {
    Below,
    Above,
    Right,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopoverWindowKind {
    NsPanel {
        non_activating: bool,
        floating: bool,
    },
    Win32Popup {
        style: u32,
        ex_style: u32,
    },
    XdgPopup {
        grab: bool,
    },
    X11OverrideRedirect {
        popup_type: bool,
    },
}

impl PopoverWindowKind {
    pub const fn for_protocol(protocol: DesktopProtocol) -> Self {
        match protocol {
            DesktopProtocol::MacOsCocoa => Self::NsPanel {
                non_activating: true,
                floating: true,
            },
            DesktopProtocol::WindowsWin32DComp => Self::Win32Popup {
                style: WS_POPUP,
                ex_style: WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            },
            DesktopProtocol::LinuxWayland => Self::XdgPopup { grab: false },
            DesktopProtocol::LinuxX11 => Self::X11OverrideRedirect { popup_type: true },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardMime {
    PlainTextUtf8,
    Custom(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum NativeCommand {
    CreateChildView {
        surface: SurfaceId,
        parent: RawParentHandle,
        format: PluginFormat,
        bounds: LogicalRect,
        scale: ScaleFactor,
    },
    CreateTopLevel {
        surface: SurfaceId,
        title: String,
        bounds: LogicalRect,
        scale: ScaleFactor,
        resizable: bool,
    },
    SpawnEscapingPopover {
        surface: SurfaceId,
        owner: SurfaceId,
        anchor: LogicalRect,
        resolved_bounds: LogicalRect,
        placement: PopoverPlacement,
        window_kind: PopoverWindowKind,
    },
    ConfigureFractionalScale {
        surface: SurfaceId,
        scale: ScaleFactor,
        wayland_scale_120: u32,
        physical_size: PhysicalSize,
    },
    SetImeCursorRect {
        surface: SurfaceId,
        rect: LogicalRect,
    },
    ArmDisplayLink {
        surface: SurfaceId,
        armed: bool,
        target_hz: u16,
    },
    SetClipboard {
        mime: ClipboardMime,
        bytes: Vec<u8>,
    },
    StartDragPayload {
        surface: SurfaceId,
        session_id: u64,
        mime: String,
        bytes: Vec<u8>,
        ghost_rect: LogicalRect,
    },
}

#[derive(Debug, Clone)]
struct SurfaceEntry {
    id: SurfaceId,
    bounds: LogicalRect,
    scale: ScaleFactor,
}

#[derive(Debug)]
pub struct OsWindowDriver {
    protocol: DesktopProtocol,
    next_surface_id: u64,
    surfaces: Vec<SurfaceEntry>,
    commands: VecDeque<NativeCommand>,
}

impl OsWindowDriver {
    pub fn new(protocol: DesktopProtocol) -> Self {
        Self {
            protocol,
            next_surface_id: 1,
            surfaces: Vec::new(),
            commands: VecDeque::new(),
        }
    }
    pub const fn protocol(&self) -> DesktopProtocol {
        self.protocol
    }
    pub fn drain_commands(&mut self) -> Vec<NativeCommand> {
        self.commands.drain(..).collect()
    }

    fn alloc_surface(&mut self, bounds: LogicalRect, scale: ScaleFactor) -> SurfaceId {
        let id = SurfaceId(self.next_surface_id);
        self.next_surface_id += 1;
        self.surfaces.push(SurfaceEntry { id, bounds, scale });
        id
    }

    fn find_mut(&mut self, id: SurfaceId) -> Result<&mut SurfaceEntry, OsError> {
        self.surfaces
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or(OsError::UnknownSurface(id))
    }

    pub fn create_child_view(
        &mut self,
        parent: RawParentHandle,
        format: PluginFormat,
        bounds: LogicalRect,
        scale: ScaleFactor,
    ) -> Result<SurfaceId, OsError> {
        if !parent.is_valid() {
            return Err(OsError::InvalidParentHandle);
        }
        if parent.protocol() != self.protocol {
            return Err(OsError::ProtocolMismatch {
                expected: self.protocol,
                found: parent.protocol(),
            });
        }
        if !parent.supports_format(format) {
            return Err(OsError::UnsupportedPluginFormat {
                protocol: self.protocol,
                format,
            });
        }
        let surface = self.alloc_surface(bounds, scale);
        self.commands.push_back(NativeCommand::CreateChildView {
            surface,
            parent,
            format,
            bounds,
            scale,
        });
        Ok(surface)
    }

    pub fn spawn_escaping_popover(
        &mut self,
        owner: SurfaceId,
        anchor: LogicalRect,
        size: LogicalSize,
        preferred: PopoverPlacement,
        work_area: LogicalRect,
    ) -> Result<SurfaceId, OsError> {
        let scale = self.find_mut(owner)?.scale;
        let (placement, resolved_bounds) = resolve_popover(anchor, size, preferred, work_area);
        let surface = self.alloc_surface(resolved_bounds, scale);
        self.commands
            .push_back(NativeCommand::SpawnEscapingPopover {
                surface,
                owner,
                anchor,
                resolved_bounds,
                placement,
                window_kind: PopoverWindowKind::for_protocol(self.protocol),
            });
        Ok(surface)
    }

    pub fn resize_surface(
        &mut self,
        surface: SurfaceId,
        bounds: LogicalRect,
        scale: ScaleFactor,
    ) -> Result<PhysicalSize, OsError> {
        let e = self.find_mut(surface)?;
        e.bounds = bounds;
        e.scale = scale;
        let physical_size = scale.to_physical_size(e.bounds.size());
        self.commands
            .push_back(NativeCommand::ConfigureFractionalScale {
                surface,
                scale,
                wayland_scale_120: scale.to_wayland_120(),
                physical_size,
            });
        Ok(physical_size)
    }

    pub fn configure_fractional_scale(
        &mut self,
        surface: SurfaceId,
        scale: ScaleFactor,
    ) -> Result<PhysicalSize, OsError> {
        let e = self.find_mut(surface)?;
        e.scale = scale;
        let physical_size = scale.to_physical_size(e.bounds.size());
        self.commands
            .push_back(NativeCommand::ConfigureFractionalScale {
                surface,
                scale,
                wayland_scale_120: scale.to_wayland_120(),
                physical_size,
            });
        Ok(physical_size)
    }

    pub fn arm_display_link(
        &mut self,
        surface: SurfaceId,
        armed: bool,
        target_hz: u16,
    ) -> Result<(), OsError> {
        let _ = self.find_mut(surface)?;
        self.commands.push_back(NativeCommand::ArmDisplayLink {
            surface,
            armed,
            target_hz,
        });
        Ok(())
    }
}

fn resolve_popover(
    anchor: LogicalRect,
    size: LogicalSize,
    preferred: PopoverPlacement,
    wa: LogicalRect,
) -> (PopoverPlacement, LogicalRect) {
    let mut placement = preferred;
    let (mut x, mut y) = match preferred {
        PopoverPlacement::Below => (anchor.x, anchor.bottom()),
        PopoverPlacement::Above => (anchor.x, anchor.y - size.height),
        PopoverPlacement::Right => (anchor.right(), anchor.y),
        PopoverPlacement::Left => (anchor.x - size.width, anchor.y),
    };
    match preferred {
        PopoverPlacement::Below
            if y + size.height > wa.bottom() && anchor.y - size.height >= wa.y =>
        {
            placement = PopoverPlacement::Above;
            y = anchor.y - size.height;
        }
        PopoverPlacement::Above if y < wa.y && anchor.bottom() + size.height <= wa.bottom() => {
            placement = PopoverPlacement::Below;
            y = anchor.bottom();
        }
        PopoverPlacement::Right if x + size.width > wa.right() && anchor.x - size.width >= wa.x => {
            placement = PopoverPlacement::Left;
            x = anchor.x - size.width;
        }
        PopoverPlacement::Left if x < wa.x && anchor.right() + size.width <= wa.right() => {
            placement = PopoverPlacement::Right;
            x = anchor.right();
        }
        _ => {}
    }
    x = x.clamp(wa.x, (wa.right() - size.width).max(wa.x));
    y = y.clamp(wa.y, (wa.bottom() - size.height).max(wa.y));
    (placement, LogicalRect::new(x, y, size.width, size.height))
}

#[derive(Debug, Clone, Default)]
pub struct WakeFlag {
    signaled: Arc<AtomicBool>,
}
impl WakeFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn signal(&self) {
        self.signaled.store(true, Ordering::Release);
    }
    pub fn take(&self) -> bool {
        self.signaled.swap(false, Ordering::AcqRel)
    }
    pub fn is_signaled(&self) -> bool {
        self.signaled.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeReasons {
    pub input_event: bool,
    pub spring_animation: bool,
    pub audio_telemetry: bool,
    pub display_link_tick: bool,
}
impl WakeReasons {
    pub const fn any(self) -> bool {
        self.input_event || self.spring_animation || self.audio_telemetry || self.display_link_tick
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopState {
    Sleeping0Hz,
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameDecision {
    Sleep0Hz,
    Render {
        reasons: WakeReasons,
        keep_display_link_armed: bool,
    },
}

#[derive(Debug)]
pub struct IdleScheduler {
    audio_wake: WakeFlag,
    pending_input: bool,
    pending_dl: bool,
    active_springs: usize,
    pub frames_rendered: u64,
}

impl IdleScheduler {
    pub fn new(audio_wake: WakeFlag) -> Self {
        Self {
            audio_wake,
            pending_input: false,
            pending_dl: false,
            active_springs: 0,
            frames_rendered: 0,
        }
    }
    pub fn push_input_event(&mut self) {
        self.pending_input = true;
    }
    pub fn set_active_springs(&mut self, n: usize) {
        self.active_springs = n;
    }
    pub fn on_display_link_tick(&mut self) {
        self.pending_dl = true;
    }

    pub fn state(&self) -> LoopState {
        if self.pending_input
            || self.pending_dl
            || self.active_springs > 0
            || self.audio_wake.is_signaled()
        {
            LoopState::Active
        } else {
            LoopState::Sleeping0Hz
        }
    }

    pub fn poll_step(&mut self) -> FrameDecision {
        let reasons = WakeReasons {
            input_event: std::mem::take(&mut self.pending_input),
            spring_animation: self.active_springs > 0,
            audio_telemetry: self.audio_wake.take(),
            display_link_tick: std::mem::take(&mut self.pending_dl),
        };
        if reasons.any() {
            self.frames_rendered += 1;
            FrameDecision::Render {
                reasons,
                keep_display_link_armed: reasons.spring_animation,
            }
        } else {
            FrameDecision::Sleep0Hz
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Backspace,
    Delete,
    Tab,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
    Space,
    Escape,
    Enter,
    Char(char),
}

impl KeyCode {
    #[inline]
    pub const fn is_text_edit_key(self) -> bool {
        matches!(
            self,
            Self::Backspace
                | Self::Delete
                | Self::Tab
                | Self::ArrowLeft
                | Self::ArrowRight
                | Self::ArrowUp
                | Self::ArrowDown
                | Self::Home
                | Self::End
                | Self::PageUp
                | Self::PageDown
                | Self::Space
                | Self::Enter
                | Self::Char(_)
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: Modifiers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDisposition {
    ConsumedByPlugin,
    PassToDawHost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusAction {
    None,
    GrabWin32Focus,
    ReleaseWin32FocusToHost,
}

#[derive(Debug, Clone)]
pub struct KeyboardPolicy {
    protocol: DesktopProtocol,
    text_focused: bool,
    win32_grabbed: bool,
    shortcuts: Vec<(KeyCode, Modifiers)>,
}

impl KeyboardPolicy {
    pub fn new(protocol: DesktopProtocol) -> Self {
        Self {
            protocol,
            text_focused: false,
            win32_grabbed: false,
            shortcuts: Vec::new(),
        }
    }
    pub fn register_shortcut(&mut self, code: KeyCode, mods: Modifiers) {
        self.shortcuts.push((code, mods));
    }

    pub fn set_text_focused(&mut self, focused: bool) -> FocusAction {
        self.text_focused = focused;
        if self.protocol != DesktopProtocol::WindowsWin32DComp {
            return FocusAction::None;
        }
        if focused && !self.win32_grabbed {
            self.win32_grabbed = true;
            FocusAction::GrabWin32Focus
        } else if !focused && self.win32_grabbed {
            self.win32_grabbed = false;
            FocusAction::ReleaseWin32FocusToHost
        } else {
            FocusAction::None
        }
    }

    pub fn on_host_focus_lost(&mut self) -> FocusAction {
        self.set_text_focused(false)
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> (KeyDisposition, FocusAction) {
        if self.text_focused {
            let m = ev.modifiers;
            if ev.code == KeyCode::Escape && !m.ctrl && !m.alt && !m.meta {
                let fa = self.set_text_focused(false);
                return (KeyDisposition::ConsumedByPlugin, fa);
            }
            let nav = matches!(
                ev.code,
                KeyCode::Backspace
                    | KeyCode::Delete
                    | KeyCode::ArrowLeft
                    | KeyCode::ArrowRight
                    | KeyCode::Home
                    | KeyCode::End
            );
            let plain = !m.ctrl
                && !m.meta
                && (!m.alt || nav || matches!(ev.code, KeyCode::Char(_)))
                && ev.code.is_text_edit_key();
            let altgr = m.ctrl && m.alt && !m.meta && matches!(ev.code, KeyCode::Char(_));
            let cmd = (m.ctrl || m.meta)
                && !m.alt
                && (nav
                    || matches!(ev.code, KeyCode::Char(c) if matches!(c.to_ascii_lowercase(), 'a' | 'c' | 'v' | 'x' | 'z' | 'y')));
            return (
                if plain || altgr || cmd {
                    KeyDisposition::ConsumedByPlugin
                } else {
                    KeyDisposition::PassToDawHost
                },
                FocusAction::None,
            );
        }
        if self.shortcuts.contains(&(ev.code, ev.modifiers)) {
            return (KeyDisposition::ConsumedByPlugin, FocusAction::None);
        }
        (KeyDisposition::PassToDawHost, FocusAction::None)
    }

    pub fn route_key(
        &mut self,
        ev: KeyEvent,
        text_input_focused: bool,
    ) -> (KeyDisposition, FocusAction) {
        let focus_change = self.set_text_focused(text_input_focused);
        let (disp, key_focus) = self.handle_key(ev);
        (
            disp,
            if key_focus != FocusAction::None {
                key_focus
            } else {
                focus_change
            },
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragPayload {
    PresetPath(String),
    ModulationSource { source_id: u32, label: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DragSession {
    pub active: bool,
    pub source: Option<WidgetId>,
    pub hover_target: Option<WidgetId>,
    pub payload: Option<DragPayload>,
    pub ghost_rect: LogicalRect,
}

impl DragSession {
    pub fn begin(source: WidgetId, payload: DragPayload, ghost_rect: LogicalRect) -> Self {
        Self {
            active: true,
            source: Some(source),
            hover_target: None,
            payload: Some(payload),
            ghost_rect,
        }
    }
    pub fn update(&mut self, pt: LogicalPoint, target: Option<WidgetId>) {
        if self.active {
            self.ghost_rect.x = pt.x;
            self.ghost_rect.y = pt.y;
            self.hover_target = target;
        }
    }
    pub fn cancel(&mut self) {
        self.active = false;
        self.payload = None;
        self.hover_target = None;
    }
    pub fn drop_on(&mut self, target: WidgetId) -> Option<DragPayload> {
        if self.active && self.hover_target == Some(target) {
            self.active = false;
            self.payload.take()
        } else {
            None
        }
    }
}
