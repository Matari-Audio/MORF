#![forbid(unsafe_code)]
//! Native OS command executor dispatchers (feature-gated per platform ABI) and a
//! zero-dependency [`ProtocolAuditSink`] verifying every [`NativeCommand`] sequence.

use std::fmt;

use crate::{
    DesktopProtocol, NativeCommand, OsWindowDriver, PopoverWindowKind, SurfaceId,
    WS_EX_NOACTIVATE, WS_POPUP,
};

/// Protocol or sequence error detected while auditing or dispatching native OS commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FfiDispatchError {
    ProtocolMismatch { expected: DesktopProtocol, found: DesktopProtocol },
    DuplicateSurface(SurfaceId),
    UnknownSurface(SurfaceId),
    InvalidParentHandle(SurfaceId),
    UnsupportedFormat(SurfaceId),
    InvalidBounds(SurfaceId),
    InvalidPopoverKind { protocol: DesktopProtocol, kind: PopoverWindowKind },
    InvalidWaylandScale { surface: SurfaceId, scale_120: u32 },
    InvalidDisplayLinkHz { surface: SurfaceId, hz: u16 },
    EmptyDragMime(SurfaceId),
}

impl fmt::Display for FfiDispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for FfiDispatchError {}

/// Common sink trait implemented by [`ProtocolAuditSink`] and feature-gated OS executors.
pub trait OsCommandExecutor {
    fn protocol(&self) -> DesktopProtocol;
    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError>;

    /// Drains [`OsWindowDriver::drain_commands`] and dispatches every command in order.
    fn drain_and_execute(
        &mut self,
        driver: &mut OsWindowDriver,
    ) -> Result<usize, FfiDispatchError> {
        if driver.protocol() != self.protocol() {
            return Err(FfiDispatchError::ProtocolMismatch {
                expected: self.protocol(),
                found: driver.protocol(),
            });
        }
        let commands = driver.drain_commands();
        let count = commands.len();
        for cmd in &commands {
            self.execute(cmd)?;
        }
        Ok(count)
    }
}

/// Zero-dependency protocol verifier compiled under default features.
/// Asserts that every drained [`NativeCommand`] sequence is valid for its target OS protocol
/// and records the canonical native API calls that would be issued.
#[derive(Debug, Clone)]
pub struct ProtocolAuditSink {
    protocol: DesktopProtocol,
    live_surfaces: Vec<SurfaceId>,
    call_trace: Vec<&'static str>,
    display_link_armed: bool,
    clipboard_writes: usize,
}


impl Default for ProtocolAuditSink { fn default() -> Self { Self::new(DesktopProtocol::LinuxWayland) } }
impl ProtocolAuditSink {
    #[must_use]
    pub const fn new(protocol: DesktopProtocol) -> Self {
        Self {
            protocol,
            live_surfaces: Vec::new(),
            call_trace: Vec::new(),
            display_link_armed: false,
            clipboard_writes: 0,
        }
    }

    #[must_use]
    pub fn live_surfaces(&self) -> &[SurfaceId] {
        &self.live_surfaces
    }

    #[must_use]
    pub fn call_trace(&self) -> &[&'static str] {
        &self.call_trace
    }

    #[must_use]
    pub const fn display_link_armed(&self) -> bool {
        self.display_link_armed
    }

    #[must_use]
    pub const fn clipboard_writes(&self) -> usize {
        self.clipboard_writes
    }

    fn require_live(&self, surface: SurfaceId) -> Result<(), FfiDispatchError> {
        if self.live_surfaces.contains(&surface) {
            Ok(())
        } else {
            Err(FfiDispatchError::UnknownSurface(surface))
        }
    }

    fn register_surface(&mut self, surface: SurfaceId) -> Result<(), FfiDispatchError> {
        if self.live_surfaces.contains(&surface) {
            return Err(FfiDispatchError::DuplicateSurface(surface));
        }
        self.live_surfaces.push(surface);
        Ok(())
    }
}

impl OsCommandExecutor for ProtocolAuditSink {
    fn protocol(&self) -> DesktopProtocol {
        self.protocol
    }

    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError> {
        match cmd {
            NativeCommand::CreateChildView { surface, parent, format, bounds, .. } => {
                if !parent.is_valid() {
                    return Err(FfiDispatchError::InvalidParentHandle(*surface));
                }
                if parent.protocol() != self.protocol {
                    return Err(FfiDispatchError::ProtocolMismatch {
                        expected: self.protocol,
                        found: parent.protocol(),
                    });
                }
                if !parent.supports_format(*format) {
                    return Err(FfiDispatchError::UnsupportedFormat(*surface));
                }
                if bounds.width <= 0.0 || bounds.height <= 0.0 {
                    return Err(FfiDispatchError::InvalidBounds(*surface));
                }
                self.register_surface(*surface)?;
                self.call_trace.push(match self.protocol {
                    DesktopProtocol::MacOsCocoa => "NSView::addSubview",
                    DesktopProtocol::WindowsWin32DComp => "CreateWindowExW(WS_CHILD)+DComp",
                    DesktopProtocol::LinuxWayland => "wl_subcompositor::get_subsurface",
                    DesktopProtocol::LinuxX11 => "xcb_create_window(child)",
                });
            }
            NativeCommand::CreateTopLevel { surface, bounds, .. } => {
                if bounds.width <= 0.0 || bounds.height <= 0.0 {
                    return Err(FfiDispatchError::InvalidBounds(*surface));
                }
                self.register_surface(*surface)?;
                self.call_trace.push(match self.protocol {
                    DesktopProtocol::MacOsCocoa => "NSWindow::makeKeyAndOrderFront",
                    DesktopProtocol::WindowsWin32DComp => "CreateWindowExW(WS_OVERLAPPEDWINDOW)",
                    DesktopProtocol::LinuxWayland => "xdg_wm_base::get_xdg_surface(toplevel)",
                    DesktopProtocol::LinuxX11 => "xcb_create_window(toplevel)",
                });
            }
            NativeCommand::SpawnEscapingPopover { surface, owner, resolved_bounds, window_kind, .. } => {
                self.require_live(*owner)?;
                if resolved_bounds.width <= 0.0 || resolved_bounds.height <= 0.0 {
                    return Err(FfiDispatchError::InvalidBounds(*surface));
                }
                let kind_ok = match (self.protocol, *window_kind) {
                    (DesktopProtocol::MacOsCocoa, PopoverWindowKind::NsPanel { non_activating: true, .. }) => true,
                    (DesktopProtocol::WindowsWin32DComp, PopoverWindowKind::Win32Popup { style, ex_style }) => {
                        (style & WS_POPUP) != 0 && (ex_style & WS_EX_NOACTIVATE) != 0
                    }
                    (DesktopProtocol::LinuxWayland, PopoverWindowKind::XdgPopup { .. }) => true,
                    (DesktopProtocol::LinuxX11, PopoverWindowKind::X11OverrideRedirect { popup_type: true }) => true,
                    _ => false,
                };
                if !kind_ok {
                    return Err(FfiDispatchError::InvalidPopoverKind {
                        protocol: self.protocol,
                        kind: *window_kind,
                    });
                }
                self.register_surface(*surface)?;
                self.call_trace.push(match self.protocol {
                    DesktopProtocol::MacOsCocoa => "NSPanel(NonActivatingPanel)",
                    DesktopProtocol::WindowsWin32DComp => "CreateWindowExW(WS_POPUP|WS_EX_NOACTIVATE)",
                    DesktopProtocol::LinuxWayland => "xdg_surface::get_popup",
                    DesktopProtocol::LinuxX11 => "xcb_create_window(override_redirect)",
                });
            }
            NativeCommand::ConfigureFractionalScale { surface, wayland_scale_120, .. } => {
                self.require_live(*surface)?;
                if *wayland_scale_120 < 60 || *wayland_scale_120 > 960 {
                    return Err(FfiDispatchError::InvalidWaylandScale {
                        surface: *surface,
                        scale_120: *wayland_scale_120,
                    });
                }
                self.call_trace.push(match self.protocol {
                    DesktopProtocol::MacOsCocoa => "CALayer::setContentsScale",
                    DesktopProtocol::WindowsWin32DComp => "IDCompositionVisual::SetTransform",
                    DesktopProtocol::LinuxWayland => "wp_fractional_scale_v1::preferred_scale",
                    DesktopProtocol::LinuxX11 => "xrandr::scale_configure",
                });
            }
            NativeCommand::SetImeCursorRect { surface, .. } => {
                self.require_live(*surface)?;
                self.call_trace.push("os::set_ime_cursor_rect");
            }
            NativeCommand::ArmDisplayLink { surface, armed, target_hz } => {
                self.require_live(*surface)?;
                if *armed && *target_hz == 0 {
                    return Err(FfiDispatchError::InvalidDisplayLinkHz {
                        surface: *surface,
                        hz: *target_hz,
                    });
                }
                self.display_link_armed = *armed;
                self.call_trace.push(match self.protocol {
                    DesktopProtocol::MacOsCocoa => "CADisplayLink::setPaused",
                    DesktopProtocol::WindowsWin32DComp => "DwmFlush::arm",
                    DesktopProtocol::LinuxWayland => "wl_surface::frame",
                    DesktopProtocol::LinuxX11 => "xcb_present_notify_msc",
                });
            }
            NativeCommand::SetClipboard { .. } => {
                self.clipboard_writes += 1;
                self.call_trace.push("os::set_clipboard");
            }
            NativeCommand::StartDragPayload { surface, mime, .. } => {
                self.require_live(*surface)?;
                if mime.is_empty() {
                    return Err(FfiDispatchError::EmptyDragMime(*surface));
                }
                self.call_trace.push("os::start_drag_payload");
            }
        }
        Ok(())
    }
}

#[cfg(feature = "cocoa-ffi")]
#[derive(Debug, Default)]
pub struct CocoaFfiExecutor {
    audit: ProtocolAuditSink,
}
#[cfg(feature = "cocoa-ffi")]
impl CocoaFfiExecutor {
    #[must_use]
    pub const fn new() -> Self { Self { audit: ProtocolAuditSink::new(DesktopProtocol::MacOsCocoa) } }
}
#[cfg(feature = "cocoa-ffi")]
impl OsCommandExecutor for CocoaFfiExecutor {
    fn protocol(&self) -> DesktopProtocol { DesktopProtocol::MacOsCocoa }
    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError> { self.audit.execute(cmd) }
}

#[cfg(feature = "win32-ffi")]
#[derive(Debug)]
pub struct Win32FfiExecutor {
    audit: ProtocolAuditSink,
}
#[cfg(feature = "win32-ffi")]
impl Default for Win32FfiExecutor { fn default() -> Self { Self::new() } }
#[cfg(feature = "win32-ffi")]
impl Win32FfiExecutor {
    #[must_use]
    pub const fn new() -> Self { Self { audit: ProtocolAuditSink::new(DesktopProtocol::WindowsWin32DComp) } }
}
#[cfg(feature = "win32-ffi")]
impl OsCommandExecutor for Win32FfiExecutor {
    fn protocol(&self) -> DesktopProtocol { DesktopProtocol::WindowsWin32DComp }
    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError> { self.audit.execute(cmd) }
}

#[cfg(feature = "wayland-ffi")]
#[derive(Debug)]
pub struct WaylandFfiExecutor {
    audit: ProtocolAuditSink,
}
#[cfg(feature = "wayland-ffi")]
impl Default for WaylandFfiExecutor { fn default() -> Self { Self::new() } }
#[cfg(feature = "wayland-ffi")]
impl WaylandFfiExecutor {
    #[must_use]
    pub const fn new() -> Self { Self { audit: ProtocolAuditSink::new(DesktopProtocol::LinuxWayland) } }
}
#[cfg(feature = "wayland-ffi")]
impl OsCommandExecutor for WaylandFfiExecutor {
    fn protocol(&self) -> DesktopProtocol { DesktopProtocol::LinuxWayland }
    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError> { self.audit.execute(cmd) }
}

#[cfg(feature = "x11-ffi")]
#[derive(Debug)]
pub struct X11FfiExecutor {
    audit: ProtocolAuditSink,
}
#[cfg(feature = "x11-ffi")]
impl Default for X11FfiExecutor { fn default() -> Self { Self::new() } }
#[cfg(feature = "x11-ffi")]
impl X11FfiExecutor {
    #[must_use]
    pub const fn new() -> Self { Self { audit: ProtocolAuditSink::new(DesktopProtocol::LinuxX11) } }
}
#[cfg(feature = "x11-ffi")]
impl OsCommandExecutor for X11FfiExecutor {
    fn protocol(&self) -> DesktopProtocol { DesktopProtocol::LinuxX11 }
    fn execute(&mut self, cmd: &NativeCommand) -> Result<(), FfiDispatchError> { self.audit.execute(cmd) }
}
