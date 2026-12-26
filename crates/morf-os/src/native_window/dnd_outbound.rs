//! Cross-platform outbound OS drag-and-drop runtimes and lifecycle helpers.

use super::{Backend, RawSurfaceHandle};
use matari_audio_drag_and_drop as dnd;
use std::ffi::c_void;
use std::io;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) enum OutboundStartErr {
    Rejected(dnd::RejectedStart<io::Error>),
    Failed(String),
}

/// Borrowed raw display/window handle adapter for [`dnd::DragOrigin`].
#[derive(Clone, Copy)]
pub(super) struct RawHandleProxy(pub(super) RawSurfaceHandle);

impl raw_window_handle::HasDisplayHandle for RawHandleProxy {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        use raw_window_handle::{
            AppKitDisplayHandle, DisplayHandle, RawDisplayHandle, WaylandDisplayHandle,
            WindowsDisplayHandle, XlibDisplayHandle,
        };
        let raw = match self.0 {
            RawSurfaceHandle::Xlib { display, .. } => RawDisplayHandle::Xlib(
                XlibDisplayHandle::new(std::ptr::NonNull::new(display as *mut c_void), 0),
            ),
            RawSurfaceHandle::Wayland { display, .. } => {
                RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
                    std::ptr::NonNull::new(display as *mut c_void)
                        .ok_or(raw_window_handle::HandleError::Unavailable)?,
                ))
            }
            RawSurfaceHandle::Win32 { .. } => {
                RawDisplayHandle::Windows(WindowsDisplayHandle::new())
            }
            RawSurfaceHandle::Metal { .. } => RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
        };
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

impl raw_window_handle::HasWindowHandle for RawHandleProxy {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        use raw_window_handle::{
            AppKitWindowHandle, RawWindowHandle, WaylandWindowHandle, Win32WindowHandle,
            WindowHandle, XlibWindowHandle,
        };
        let raw = match self.0 {
            RawSurfaceHandle::Xlib { window, .. } => {
                RawWindowHandle::Xlib(XlibWindowHandle::new(window as std::ffi::c_ulong))
            }
            RawSurfaceHandle::Wayland { surface, .. } => {
                RawWindowHandle::Wayland(WaylandWindowHandle::new(
                    std::ptr::NonNull::new(surface as *mut c_void)
                        .ok_or(raw_window_handle::HandleError::Unavailable)?,
                ))
            }
            RawSurfaceHandle::Win32 { hwnd, hinstance } => {
                let mut h = Win32WindowHandle::new(
                    std::num::NonZeroIsize::new(hwnd as isize)
                        .ok_or(raw_window_handle::HandleError::Unavailable)?,
                );
                h.hinstance = std::num::NonZeroIsize::new(hinstance as isize);
                RawWindowHandle::Win32(h)
            }
            RawSurfaceHandle::Metal { ns_view } => {
                RawWindowHandle::AppKit(AppKitWindowHandle::new(
                    std::ptr::NonNull::new(ns_view as *mut c_void)
                        .ok_or(raw_window_handle::HandleError::Unavailable)?,
                ))
            }
        };
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

pub(super) fn outbound_route_for(raw: RawSurfaceHandle) -> dnd::SessionRoute {
    use dnd::{NativeProtocol, SessionRoute, SourceContext};
    match raw {
        #[cfg(target_os = "linux")]
        RawSurfaceHandle::Xlib { .. } => SessionRoute {
            protocol: dnd::x11_outbound_protocol(),
            source: SourceContext::EmbeddedX11,
        },
        #[cfg(not(target_os = "linux"))]
        RawSurfaceHandle::Xlib { .. } => SessionRoute {
            protocol: NativeProtocol::Xdnd,
            source: SourceContext::EmbeddedX11,
        },
        RawSurfaceHandle::Wayland { .. } => SessionRoute {
            protocol: NativeProtocol::WaylandDataDevice,
            source: SourceContext::Wayland,
        },
        RawSurfaceHandle::Win32 { .. } => SessionRoute {
            protocol: NativeProtocol::Ole,
            source: SourceContext::EmbeddedWin32,
        },
        RawSurfaceHandle::Metal { .. } => SessionRoute {
            protocol: NativeProtocol::AppKit,
            source: SourceContext::EmbeddedAppKit,
        },
    }
}

pub(super) struct RawDragAdapter<'a> {
    pub(super) raw: RawSurfaceHandle,
    pub(super) backend: &'a mut Backend,
    pub(super) start_err: Option<String>,
}

impl dnd::ToolkitAdapter for RawDragAdapter<'_> {
    type Error = io::Error;
    fn outbound_route(&self) -> Option<dnd::SessionRoute> {
        Some(outbound_route_for(self.raw))
    }
    fn schedule_outbound(
        &mut self,
        ticket: dnd::StartTicket,
    ) -> Result<(), dnd::RejectedStart<Self::Error>> {
        match self.backend {
            Backend::Headless(_) => Err(ticket.reject(io::Error::other(
                "headless backend cannot run native outbound drag",
            ))),
            #[cfg(target_os = "linux")]
            Backend::Wayland(win) => {
                let route = ticket.route().unwrap_or(dnd::SessionRoute {
                    protocol: dnd::NativeProtocol::WaylandDataDevice,
                    source: dnd::SourceContext::Wayland,
                });
                if let Err(err) = ticket.start_wayland(WaylandDragRuntime { win, route }) {
                    self.start_err = Some(err.to_string());
                }
                Ok(())
            }
            #[cfg(target_os = "linux")]
            Backend::X11(win) => {
                let proxy = RawHandleProxy(self.raw);
                let origin = match dnd::DragOrigin::from_window(&proxy) {
                    Ok(origin) => origin,
                    Err(err) => return Err(ticket.reject(io::Error::other(format!("{err:?}")))),
                };
                match win.start_outbound_drag(ticket, origin) {
                    Ok(()) => Ok(()),
                    Err(OutboundStartErr::Rejected(rejected)) => Err(rejected),
                    Err(OutboundStartErr::Failed(msg)) => {
                        self.start_err = Some(msg);
                        Ok(())
                    }
                }
            }
            #[cfg(target_os = "windows")]
            Backend::Win32(_) => {
                let proxy = RawHandleProxy(self.raw);
                let origin = match dnd::DragOrigin::from_window(&proxy) {
                    Ok(origin) => origin,
                    Err(err) => return Err(ticket.reject(io::Error::other(format!("{err:?}")))),
                };
                if let Err(err) = ticket.start(&mut dnd::NativeRuntime, origin) {
                    self.start_err = Some(format!("{err:?}"));
                }
                Ok(())
            }
            #[cfg(target_os = "macos")]
            Backend::AppKit(win) => {
                match win.start_outbound_drag(&RawHandleProxy(self.raw), ticket) {
                    Ok(()) => Ok(()),
                    Err(OutboundStartErr::Rejected(rejected)) => Err(rejected),
                    Err(OutboundStartErr::Failed(msg)) => {
                        self.start_err = Some(msg);
                        Ok(())
                    }
                }
            }
        }
    }
    fn drive_inbound(
        &mut self,
        _: &mut dyn dnd::InboundHandler,
    ) -> Result<dnd::InboundDisposition, Self::Error> {
        Ok(dnd::InboundDisposition::Unhandled)
    }
}

/// Converts straight RGBA8 pixels to premultiplied BGRA8 as required by `DragImage::new`.
/// Preserves non-4-byte-multiple lengths so `DragImage::new` still reports `ByteLength`.
pub(super) fn rgba8_to_premul_bgra8(rgba: &[u8]) -> Vec<u8> {
    let (chunks, rem) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(rgba.len());
    for &[r, g, b, a_u8] in chunks {
        let a = u16::from(a_u8);
        out.extend_from_slice(&[
            ((u16::from(b) * a + 127) / 255) as u8,
            ((u16::from(g) * a + 127) / 255) as u8,
            ((u16::from(r) * a + 127) / 255) as u8,
            a_u8,
        ]);
    }
    out.extend_from_slice(rem);
    out
}

/// Returns `true` iff Win32 must synthesize `PointerUp(1, ...)` after modal `DoDragDrop`.
#[allow(dead_code)]
pub(super) const fn win32_should_synthesize_lmb_up(
    pre_up_seq: u64,
    post_up_seq: u64,
    lbutton_key_state: i16,
) -> bool {
    post_up_seq == pre_up_seq && lbutton_key_state >= 0
}

/// Retain-before-release slot for tracking an initiating native drag event (AppKit `NSEvent*`).
#[allow(dead_code)]
#[derive(Debug)]
pub(super) struct RetainedEventSlot<T: Copy> {
    current: Option<T>,
}

#[allow(dead_code)]
impl<T: Copy> RetainedEventSlot<T> {
    pub(super) const fn new() -> Self {
        Self { current: None }
    }
    pub(super) fn replace(
        &mut self,
        next: Option<T>,
        retain: impl FnOnce(T),
        release: impl FnOnce(T),
    ) {
        if let Some(ev) = next {
            retain(ev);
        }
        if let Some(old) = std::mem::replace(&mut self.current, next) {
            release(old);
        }
    }
    pub(super) fn take_or_fallback(
        &mut self,
        fallback: impl FnOnce() -> Option<T>,
        retain: impl FnOnce(T),
    ) -> Option<T> {
        if let Some(ev) = self.current.take() {
            return Some(ev);
        }
        let ev = fallback()?;
        retain(ev);
        Some(ev)
    }
    pub(super) fn clear(&mut self, release: impl FnOnce(T)) {
        if let Some(old) = self.current.take() {
            release(old);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::super::linux_sys::{Ptr, WakeFd, close, mmap, munmap, syscall};
    use super::super::wayland::{
        WL_MARSHAL_FLAG_DESTROY as DESTROY, WL_SHM_FORMAT_ARGB8888, WaylandWindow,
        WlMarshalFlagsFn, create_shm_fd, protocol_interface,
    };
    use matari_audio_drag_and_drop::{
        DragPreview, FileSet, LinuxOutcome, PreviewFailureStage, PreviewStatus, SessionRoute,
        WaylandIcon, WaylandReporter, WaylandRuntimePort, WaylandSourceReporter, X11PointerEvent,
    };
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::io::{self, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use wayland_client::protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface};

    /// Exact Xlib `XButtonEvent` layout (matches `/usr/include/X11/Xlib.h`).
    #[repr(C)]
    pub(in super::super) struct XButtonEvent {
        pub(in super::super) ev_type: c_int,
        pub(in super::super) serial: c_ulong,
        pub(in super::super) send_event: c_int,
        pub(in super::super) display: Ptr,
        pub(in super::super) window: c_ulong,
        pub(in super::super) root: c_ulong,
        pub(in super::super) subwindow: c_ulong,
        pub(in super::super) time: c_ulong,
        pub(in super::super) x: c_int,
        pub(in super::super) y: c_int,
        pub(in super::super) x_root: c_int,
        pub(in super::super) y_root: c_int,
        pub(in super::super) state: c_uint,
        pub(in super::super) button: c_uint,
        pub(in super::super) same_screen: c_int,
    }

    pub(in super::super) fn x11_pointer_event_from_button(
        ev: &XButtonEvent,
    ) -> Option<X11PointerEvent> {
        if ev.ev_type != 4 || !(1..=3).contains(&ev.button) {
            return None;
        }
        Some(X11PointerEvent {
            root: ev.root as u32,
            root_x: ev.x_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            root_y: ev.y_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            time: ev.time as u32,
        })
    }

    /// Extracts `(event_x, event_y, state)` from an x11rb primary-button release during a drag grab
    /// so MORF's button/gesture state never stays stuck pressed across the split Xlib/x11rb connection.
    pub(in super::super) fn x11_lmb_release_event(
        ev: &x11rb::protocol::Event,
    ) -> Option<(f32, f32, i32)> {
        if let x11rb::protocol::Event::ButtonRelease(rel) = ev
            && rel.detail == 1
        {
            Some((
                f32::from(rel.event_x),
                f32::from(rel.event_y),
                i32::from(u16::from(rel.state)),
            ))
        } else {
            None
        }
    }

    /// Converts an Xlib `ButtonPress` into an x11rb `Event::ButtonPress` so an active Hyprland
    /// XWayland `X11Session` can observe subsequent primary presses and retire stale sources.
    pub(in super::super) fn x11_synthetic_button_press(
        btn: &XButtonEvent,
    ) -> x11rb::protocol::Event {
        x11rb::protocol::Event::ButtonPress(x11rb::protocol::xproto::ButtonPressEvent {
            response_type: 4,
            detail: btn.button as u8,
            sequence: 0,
            time: btn.time as u32,
            root: btn.root as u32,
            event: btn.window as u32,
            child: btn.subwindow as u32,
            root_x: btn.x_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            root_y: btn.y_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            event_x: btn.x.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            event_y: btn.y.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            state: x11rb::protocol::xproto::KeyButMask::from(btn.state as u16),
            same_screen: btn.same_screen != 0,
        })
    }

    /// Converts an Xlib `ButtonRelease` into an x11rb `Event::ButtonRelease` so an active
    /// `X11Session` observes releases even when Xlib receives them instead of the x11rb grab.
    pub(in super::super) fn x11_synthetic_button_release(
        btn: &XButtonEvent,
    ) -> x11rb::protocol::Event {
        x11rb::protocol::Event::ButtonRelease(x11rb::protocol::xproto::ButtonReleaseEvent {
            response_type: 5,
            detail: btn.button as u8,
            sequence: 0,
            time: btn.time as u32,
            root: btn.root as u32,
            event: btn.window as u32,
            child: btn.subwindow as u32,
            root_x: btn.x_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            root_y: btn.y_root.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            event_x: btn.x.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            event_y: btn.y.clamp(i16::MIN as c_int, i16::MAX as c_int) as i16,
            state: x11rb::protocol::xproto::KeyButMask::from(btn.state as u16),
            same_screen: btn.same_screen != 0,
        })
    }

    pub(in super::super) struct WaylandDragIcon {
        surface: Ptr,
        buffer: Ptr,
        pool: Ptr,
        fd: c_int,
        ptr: Ptr,
        size: usize,
        compositor_ver: u32,
    }

    impl WaylandDragIcon {
        fn create(
            win: &WaylandWindow,
            preview: &DragPreview,
        ) -> Result<(Self, WaylandIcon), PreviewFailureStage> {
            let icon = preview
                .wayland_icon(win.scale.round().clamp(1.0, 4.0) as i32)
                .map_err(|_| PreviewFailureStage::Bitmap)?;
            let [w, h] = icon.buffer_size;
            let stride = w
                .checked_mul(4)
                .filter(|&s| s > 0 && h > 0)
                .ok_or(PreviewFailureStage::Bitmap)?;
            let size = icon.pixels.len();
            let size_i32 = i32::try_from(size)
                .ok()
                .filter(|&s| s > 0)
                .ok_or(PreviewFailureStage::Bitmap)?;
            let fd = create_shm_fd(size).map_err(|_| PreviewFailureStage::Bitmap)?;
            let ptr = unsafe { mmap(null_mut(), size, 3, 1, fd, 0) };
            if ptr.is_null() || ptr == (-1isize) as Ptr {
                unsafe { close(fd) };
                return Err(PreviewFailureStage::Bitmap);
            }
            unsafe { std::ptr::copy_nonoverlapping(icon.pixels.as_ptr(), ptr.cast::<u8>(), size) };
            let mf = win.marshal_flags;
            let mut res = Self {
                surface: null_mut(),
                buffer: null_mut(),
                pool: null_mut(),
                fd,
                ptr,
                size,
                compositor_ver: win.compositor_ver,
            };
            res.surface = unsafe {
                mf(
                    win.compositor,
                    0,
                    protocol_interface::<WlSurface>(),
                    win.compositor_ver,
                    0,
                    null::<c_void>(),
                )
            };
            if res.surface.is_null() {
                res.destroy(mf);
                return Err(PreviewFailureStage::Attach);
            }
            win.assign_queue(res.surface);
            res.pool = unsafe {
                mf(
                    win.shm,
                    0,
                    win.shm_pool_iface,
                    1,
                    0,
                    null::<c_void>(),
                    fd,
                    size_i32,
                )
            };
            if res.pool.is_null() {
                res.destroy(mf);
                return Err(PreviewFailureStage::Attach);
            }
            win.assign_queue(res.pool);
            res.buffer = unsafe {
                mf(
                    res.pool,
                    0,
                    win.buffer_iface,
                    1,
                    0,
                    null::<c_void>(),
                    0i32,
                    w,
                    h,
                    stride,
                    WL_SHM_FORMAT_ARGB8888,
                )
            };
            if res.buffer.is_null() {
                res.destroy(mf);
                return Err(PreviewFailureStage::Attach);
            }
            win.assign_queue(res.buffer);
            Ok((res, icon))
        }

        /// Commits the icon surface AFTER `wl_data_device.start_drag` assigns the drag-icon role.
        fn commit_after_start(&self, mf: WlMarshalFlagsFn, icon: &WaylandIcon) {
            unsafe {
                if self.compositor_ver >= 3 {
                    mf(self.surface, 8, null(), self.compositor_ver, 0, icon.scale);
                }
                if self.compositor_ver >= 5 {
                    mf(
                        self.surface,
                        1,
                        null(),
                        self.compositor_ver,
                        0,
                        self.buffer,
                        0i32,
                        0i32,
                    );
                    mf(
                        self.surface,
                        10,
                        null(),
                        self.compositor_ver,
                        0,
                        icon.offset[0],
                        icon.offset[1],
                    );
                } else {
                    mf(
                        self.surface,
                        1,
                        null(),
                        self.compositor_ver,
                        0,
                        self.buffer,
                        icon.offset[0],
                        icon.offset[1],
                    );
                }
                if self.compositor_ver >= 4 {
                    mf(
                        self.surface,
                        9,
                        null(),
                        self.compositor_ver,
                        0,
                        0i32,
                        0i32,
                        icon.buffer_size[0],
                        icon.buffer_size[1],
                    );
                } else {
                    mf(
                        self.surface,
                        2,
                        null(),
                        self.compositor_ver,
                        0,
                        0i32,
                        0i32,
                        icon.logical_size[0],
                        icon.logical_size[1],
                    );
                }
                mf(self.surface, 6, null(), self.compositor_ver, 0);
            }
        }

        fn destroy(&mut self, mf: WlMarshalFlagsFn) {
            unsafe {
                if !self.surface.is_null() {
                    mf(self.surface, 0, null(), self.compositor_ver, DESTROY);
                    self.surface = null_mut();
                }
                if !self.buffer.is_null() {
                    mf(self.buffer, 0, null(), 1, DESTROY);
                    self.buffer = null_mut();
                }
                if !self.pool.is_null() {
                    mf(self.pool, 1, null(), 1, DESTROY);
                    self.pool = null_mut();
                }
                if !self.ptr.is_null() && self.size > 0 {
                    munmap(self.ptr, self.size);
                    self.ptr = null_mut();
                    self.size = 0;
                }
                if self.fd >= 0 {
                    close(self.fd);
                    self.fd = -1;
                }
            }
        }
    }

    pub(in super::super) struct WlOutboundSource {
        proxy: Ptr,
        version: u32,
        offers: Vec<(String, Arc<[u8]>)>,
        reporter: WaylandSourceReporter,
        wake: Arc<WakeFd>,
        icon: Option<WaylandDragIcon>,
        input: *mut super::super::wayland::WlInputState,
        terminal: bool,
        release_owed: bool,
    }

    impl WlOutboundSource {
        pub(in super::super) fn is_terminal(&self) -> bool {
            self.terminal
        }
        #[cfg(test)]
        pub(in super::super) fn bind_input(
            &mut self,
            input: *mut super::super::wayland::WlInputState,
        ) {
            self.input = input;
        }
        #[cfg(test)]
        pub(super) fn is_transfer_ready(&self) -> bool {
            self.reporter.is_transfer_ready()
        }
        fn release_primary_button(&mut self) {
            if std::mem::take(&mut self.release_owed) && !self.input.is_null() {
                // SAFETY: `WlOutboundSource` is owned by `(*input).outbound_sources` and swept
                // during `WaylandWindow::destroy` before `input` is freed.
                unsafe { &mut *self.input }.finish_outbound_drag_release();
            }
        }
        pub(in super::super) fn on_send(&mut self, mime: &str, fd: OwnedFd) {
            if self.terminal {
                return;
            }
            if let Some((_, bytes)) = self.offers.iter().find(|(m, _)| m == mime) {
                self.reporter.data_requested();
                self.wake.wake();
                spawn_fd_writer(fd, Arc::clone(bytes));
            }
        }
        pub(in super::super) fn on_drop_performed(&mut self) {
            self.reporter.drop_performed();
            self.release_primary_button();
            self.wake.wake();
        }
        pub(in super::super) fn on_dnd_finished(&mut self) {
            self.reporter.finish_linux(LinuxOutcome::Exported);
            self.terminal = true;
            self.release_primary_button();
            self.wake.wake();
        }
        pub(in super::super) fn on_cancelled(&mut self) {
            self.reporter.finish_linux(LinuxOutcome::Cancelled);
            self.terminal = true;
            self.release_primary_button();
            self.wake.wake();
        }
        pub(in super::super) fn retire(&mut self) {
            if !self.terminal {
                self.reporter.retire();
                self.terminal = true;
                self.wake.wake();
            }
        }
    }

    #[repr(C)]
    struct WlDataSourceListener {
        target: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
        send: unsafe extern "C" fn(Ptr, Ptr, *const c_char, c_int),
        cancelled: unsafe extern "C" fn(Ptr, Ptr),
        dnd_drop_performed: unsafe extern "C" fn(Ptr, Ptr),
        dnd_finished: unsafe extern "C" fn(Ptr, Ptr),
        action: unsafe extern "C" fn(Ptr, Ptr, u32),
    }

    unsafe extern "C" fn wl_src_target(_: Ptr, _: Ptr, _: *const c_char) {}
    unsafe extern "C" fn wl_src_send(data: Ptr, _: Ptr, mime: *const c_char, fd: c_int) {
        // SAFETY: Wayland transfers fd ownership to `wl_data_source.send`; wrap immediately so it never leaks.
        let owned_fd = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
        if data.is_null() || mime.is_null() {
            return;
        }
        let Some(owned_fd) = owned_fd else {
            return;
        };
        if let Ok(mime_str) = unsafe { CStr::from_ptr(mime) }.to_str() {
            unsafe { &mut *data.cast::<WlOutboundSource>() }.on_send(mime_str, owned_fd);
        }
    }
    unsafe extern "C" fn wl_src_cancelled(data: Ptr, _: Ptr) {
        if !data.is_null() {
            unsafe { &mut *data.cast::<WlOutboundSource>() }.on_cancelled();
        }
    }
    unsafe extern "C" fn wl_src_drop_performed(data: Ptr, _: Ptr) {
        if !data.is_null() {
            unsafe { &mut *data.cast::<WlOutboundSource>() }.on_drop_performed();
        }
    }
    unsafe extern "C" fn wl_src_dnd_finished(data: Ptr, _: Ptr) {
        if !data.is_null() {
            unsafe { &mut *data.cast::<WlOutboundSource>() }.on_dnd_finished();
        }
    }
    unsafe extern "C" fn wl_src_action(_: Ptr, _: Ptr, _: u32) {}

    static WL_DATA_SOURCE_LISTENER: WlDataSourceListener = WlDataSourceListener {
        target: wl_src_target,
        send: wl_src_send,
        cancelled: wl_src_cancelled,
        dnd_drop_performed: wl_src_drop_performed,
        dnd_finished: wl_src_dnd_finished,
        action: wl_src_action,
    };

    fn block_sigpipe_on_thread() {
        #[cfg(target_arch = "x86_64")]
        const SYS_RT_SIGPROCMASK: c_long = 14;
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        const SYS_RT_SIGPROCMASK: c_long = 135;
        #[cfg(target_arch = "x86")]
        const SYS_RT_SIGPROCMASK: c_long = 175;
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64",
            target_arch = "x86"
        )))]
        const SYS_RT_SIGPROCMASK: c_long = -1;
        if SYS_RT_SIGPROCMASK >= 0 {
            let mask: u64 = 1u64 << (13 - 1);
            unsafe {
                syscall(
                    SYS_RT_SIGPROCMASK,
                    0 as c_int,
                    &mask as *const u64,
                    null_mut::<u64>(),
                    8usize,
                )
            };
        }
    }

    pub(in super::super) fn write_all_to_fd(fd: OwnedFd, bytes: Arc<[u8]>) {
        let mut file = std::fs::File::from(fd);
        let mut written = 0usize;
        while written < bytes.len() {
            match file.write(&bytes[written..]) {
                Ok(0) => break,
                Ok(n) => written += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    pub(in super::super) fn spawn_fd_writer(fd: OwnedFd, bytes: Arc<[u8]>) {
        let _ = std::thread::Builder::new()
            .name("morf-wl-dnd-send".into())
            .spawn(move || {
                block_sigpipe_on_thread();
                write_all_to_fd(fd, bytes);
            });
    }

    /// Sweeps terminal (or all, when `force_all`) Wayland outbound sources strictly outside C callbacks.
    /// Returns `true` if any source was destroyed.
    pub(in super::super) fn sweep_outbound_sources(
        sources: &mut Vec<*mut WlOutboundSource>,
        mf: WlMarshalFlagsFn,
        force_all: bool,
    ) -> bool {
        let (mut destroyed, mut idx) = (false, 0);
        while idx < sources.len() {
            let ptr = sources[idx];
            if ptr.is_null() {
                sources.swap_remove(idx);
                continue;
            }
            if force_all || unsafe { (*ptr).is_terminal() } {
                sources.swap_remove(idx);
                let mut src = unsafe { Box::from_raw(ptr) };
                if force_all {
                    src.retire();
                }
                if !src.proxy.is_null() {
                    unsafe { mf(src.proxy, 1, null(), src.version, DESTROY) };
                    src.proxy = null_mut();
                }
                if let Some(icon) = &mut src.icon {
                    icon.destroy(mf);
                }
                destroyed = true;
            } else {
                idx += 1;
            }
        }
        destroyed
    }

    pub(super) struct WaylandDragRuntime<'a> {
        pub(super) win: &'a mut WaylandWindow,
        pub(super) route: SessionRoute,
    }

    impl WaylandRuntimePort for WaylandDragRuntime<'_> {
        type Error = io::Error;

        fn start_drag(
            self,
            files: FileSet,
            reporter: WaylandReporter,
        ) -> Result<SessionRoute, Self::Error> {
            let win = self.win;
            if win.data_manager.is_null() || win.input.is_null() || win.surface.is_null() {
                return Err(io::Error::other(
                    "Wayland window missing data_device_manager, seat input, or surface",
                ));
            }
            win.sweep_outbound_sources(false);
            let (device, data_version, serial) = unsafe {
                let st = &*win.input;
                (st.drops.device, st.drops.version, st.last_press_serial)
            };
            if device.is_null() {
                return Err(io::Error::other("Wayland wl_data_device unavailable"));
            }
            if serial == 0 {
                return Err(io::Error::other(
                    "Wayland outbound drag requires an initiating pointer button press serial",
                ));
            }
            let mf = win.marshal_flags;
            let source = unsafe {
                mf(
                    win.data_manager,
                    0,
                    protocol_interface::<WlDataSource>(),
                    data_version,
                    0,
                    null::<c_void>(),
                )
            };
            if source.is_null() {
                return Err(io::Error::other(
                    "wl_data_device_manager.create_data_source failed",
                ));
            }
            win.assign_queue(source);

            let (mut offers, mut c_mimes) = (Vec::new(), Vec::new());
            for offer in files.offers() {
                if let Ok(c_mime) = CString::new(offer.mime_type()) {
                    c_mimes.push(c_mime);
                    offers.push((
                        offer.mime_type().to_owned(),
                        Arc::<[u8]>::from(offer.into_data()),
                    ));
                }
            }
            let icon_pair = if let Some(preview) = files.preview()
                && !win.compositor.is_null()
                && !win.shm.is_null()
            {
                match WaylandDragIcon::create(win, preview) {
                    Ok(pair) => {
                        reporter.preview(PreviewStatus::Attached);
                        Some(pair)
                    }
                    Err(stage) => {
                        reporter.preview(PreviewStatus::Unavailable {
                            stage,
                            native_code: None,
                        });
                        None
                    }
                }
            } else {
                None
            };
            let (icon_res, icon_meta) = match icon_pair {
                Some((r, m)) => (Some(r), Some(m)),
                None => (None, None),
            };
            let icon_surface = icon_res.as_ref().map_or(null_mut(), |i| i.surface);

            let state_ptr = Box::into_raw(Box::new(WlOutboundSource {
                proxy: source,
                version: data_version,
                offers,
                reporter: WaylandSourceReporter::new(reporter),
                wake: Arc::clone(&win.wake),
                icon: icon_res,
                input: win.input,
                terminal: false,
                release_owed: true,
            }));
            unsafe {
                (win.proxy_add_listener)(
                    source,
                    std::ptr::from_ref(&WL_DATA_SOURCE_LISTENER).cast(),
                    state_ptr.cast(),
                );
                for c_mime in &c_mimes {
                    mf(source, 0, null(), data_version, 0, c_mime.as_ptr());
                }
                if data_version >= 3 {
                    mf(source, 2, null(), data_version, 0, 1u32);
                }
                (*win.input).outbound_sources.push(state_ptr);
                mf(
                    device,
                    0,
                    null(),
                    data_version,
                    0,
                    source,
                    win.surface,
                    icon_surface,
                    serial,
                );
                if let (Some(icon), Some(meta)) = ((*state_ptr).icon.as_ref(), icon_meta.as_ref()) {
                    icon.commit_after_start(mf, meta);
                }
            }
            win.flush_track();
            Ok(self.route)
        }
    }

    #[cfg(test)]
    pub(in super::super) fn make_test_source(
        offers: Vec<(String, Arc<[u8]>)>,
        reporter: WaylandReporter,
    ) -> WlOutboundSource {
        WlOutboundSource {
            proxy: null_mut(),
            version: 3,
            offers,
            reporter: WaylandSourceReporter::new(reporter),
            wake: Arc::new(WakeFd::new()),
            icon: None,
            input: null_mut(),
            terminal: false,
            release_owed: true,
        }
    }
}

#[cfg(target_os = "linux")]
use linux_impl::WaylandDragRuntime;
#[cfg(all(target_os = "linux", test))]
pub(super) use linux_impl::make_test_source;
#[cfg(target_os = "linux")]
pub(super) use linux_impl::{
    WlOutboundSource, XButtonEvent, spawn_fd_writer, sweep_outbound_sources, x11_lmb_release_event,
    x11_pointer_event_from_button, x11_synthetic_button_press, x11_synthetic_button_release,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_lmb_release_synthesis_decision_table() {
        assert!(win32_should_synthesize_lmb_up(7, 7, 0));
        assert!(!win32_should_synthesize_lmb_up(7, 8, 0));
        assert!(!win32_should_synthesize_lmb_up(7, 7, -32768));
        assert!(!win32_should_synthesize_lmb_up(7, 8, -32768));
    }

    #[test]
    fn appkit_retained_event_slot_lifecycle_and_self_replace() {
        let refs = std::cell::RefCell::new(std::collections::HashMap::<usize, i32>::new());
        let retain = |id: usize| {
            *refs.borrow_mut().entry(id).or_insert(0) += 1;
        };
        let release = |id: usize| {
            let mut map = refs.borrow_mut();
            let c = map.get_mut(&id).unwrap();
            *c -= 1;
            assert!(*c >= 0);
        };
        let mut slot = RetainedEventSlot::new();
        slot.replace(Some(1), retain, release);
        slot.replace(Some(1), retain, release);
        slot.replace(Some(2), retain, release);
        assert_eq!(
            (
                refs.borrow().get(&1).copied(),
                refs.borrow().get(&2).copied()
            ),
            (Some(0), Some(1))
        );
        let taken = slot.take_or_fallback(|| Some(99), retain).unwrap();
        assert_eq!(taken, 2);
        release(taken);
        let fb = slot.take_or_fallback(|| Some(99), retain).unwrap();
        assert_eq!((fb, refs.borrow().get(&99).copied()), (99, Some(1)));
        release(fb);
        slot.replace(Some(3), retain, release);
        slot.clear(release);
        slot.clear(release);
        assert_eq!(
            (
                refs.borrow().get(&2).copied(),
                refs.borrow().get(&99).copied(),
                refs.borrow().get(&3).copied()
            ),
            (Some(0), Some(0), Some(0))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_button_event_extracts_only_real_presses_and_matches_outbound_protocol() {
        use std::ffi::{c_int, c_uint};
        let make = |ev_type: c_int, button: c_uint| XButtonEvent {
            ev_type,
            serial: 1,
            send_event: 0,
            display: std::ptr::null_mut(),
            window: 42,
            root: 77,
            subwindow: 0,
            time: 987_654,
            x: 10,
            y: 20,
            x_root: 640,
            y_root: 480,
            state: 0,
            button,
            same_screen: 1,
        };
        assert_eq!(
            x11_pointer_event_from_button(&make(4, 1)),
            Some(dnd::X11PointerEvent {
                root: 77,
                root_x: 640,
                root_y: 480,
                time: 987_654
            })
        );
        assert!(
            x11_pointer_event_from_button(&make(4, 2)).is_some()
                && x11_pointer_event_from_button(&make(4, 3)).is_some()
        );
        for wheel in 4..=7 {
            assert!(x11_pointer_event_from_button(&make(4, wheel)).is_none());
        }
        assert!(x11_pointer_event_from_button(&make(5, 1)).is_none());
        let route = outbound_route_for(RawSurfaceHandle::Xlib {
            display: 1,
            window: 2,
        });
        assert_eq!(
            (route.protocol, route.source),
            (
                dnd::x11_outbound_protocol(),
                dnd::SourceContext::EmbeddedX11
            )
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_source_reporter_lifecycle_retire_and_async_pipe_writer() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        struct Port(Option<dnd::WaylandReporter>);
        impl dnd::WaylandRuntimePort for &mut Port {
            type Error = io::Error;
            fn start_drag(
                self,
                _: dnd::FileSet,
                r: dnd::WaylandReporter,
            ) -> Result<dnd::SessionRoute, Self::Error> {
                self.0 = Some(r);
                Ok(dnd::SessionRoute {
                    protocol: dnd::NativeProtocol::WaylandDataDevice,
                    source: dnd::SourceContext::Wayland,
                })
            }
        }
        struct Adapter<'a>(&'a mut Port);
        impl dnd::ToolkitAdapter for Adapter<'_> {
            type Error = io::Error;
            fn outbound_route(&self) -> Option<dnd::SessionRoute> {
                Some(dnd::SessionRoute {
                    protocol: dnd::NativeProtocol::WaylandDataDevice,
                    source: dnd::SourceContext::Wayland,
                })
            }
            fn schedule_outbound(
                &mut self,
                ticket: dnd::StartTicket,
            ) -> Result<(), dnd::RejectedStart<Self::Error>> {
                ticket
                    .start_wayland(&mut *self.0)
                    .map_err(|e| panic!("unexpected wayland start err: {e}"))
            }
            fn drive_inbound(
                &mut self,
                _: &mut dyn dnd::InboundHandler,
            ) -> Result<dnd::InboundDisposition, Self::Error> {
                Ok(dnd::InboundDisposition::Unhandled)
            }
        }
        let tmp = std::env::temp_dir().join(format!("morf_wl_dnd_{}.wav", std::process::id()));
        std::fs::write(&tmp, b"RIFF").unwrap();
        let uri_bytes: Arc<[u8]> = format!("file://{}\r\n", tmp.display()).into_bytes().into();
        let start_one = || {
            let (mut ctrl, mut port) = (dnd::Controller::new(), Port(None));
            ctrl.start_outbound(
                &mut Adapter(&mut port),
                dnd::FileSet::try_from_paths([tmp.clone()]).unwrap(),
            )
            .unwrap();
            (ctrl, port.0.take().unwrap())
        };

        let (mut ctrl, rep) = start_one();
        let mut src = make_test_source(vec![("text/uri-list".into(), Arc::clone(&uri_bytes))], rep);
        let (mut rx, tx) = UnixStream::pair().unwrap();
        src.on_send("text/uri-list", tx.into());
        let mut got = Vec::new();
        rx.read_to_end(&mut got).unwrap();
        assert_eq!(got, &*uri_bytes);
        assert!(!src.is_terminal() && !src.is_transfer_ready());
        let (mut rx_unk, tx_unk) = UnixStream::pair().unwrap();
        src.on_send("application/x-unknown", tx_unk.into());
        assert_eq!(rx_unk.read_to_end(&mut Vec::new()).unwrap(), 0);
        src.on_drop_performed();
        assert!(src.is_transfer_ready());
        src.on_dnd_finished();
        assert!(src.is_terminal());
        let mut evs = Vec::new();
        crate::dnd::map_dnd_events(ctrl.update(), &mut evs);
        assert!(evs.contains(&super::super::NativeEvent::OutboundDrag(
            crate::dnd::OutboundDragEvent::Finished(crate::dnd::OutboundDragOutcome::Copied)
        )));

        let (mut ctrl2, rep2) = start_one();
        let mut src2 = make_test_source(
            vec![("text/uri-list".into(), vec![b'x'; 256 * 1024].into())],
            rep2,
        );
        let (rx_closed, tx_closed) = UnixStream::pair().unwrap();
        drop(rx_closed);
        src2.on_send("text/uri-list", tx_closed.into());
        src2.on_cancelled();
        assert!(src2.is_terminal());
        let mut evs2 = Vec::new();
        crate::dnd::map_dnd_events(ctrl2.update(), &mut evs2);
        assert!(evs2.contains(&super::super::NativeEvent::OutboundDrag(
            crate::dnd::OutboundDragEvent::Finished(crate::dnd::OutboundDragOutcome::Cancelled)
        )));

        let (mut ctrl3, rep3) = start_one();
        let mut src3 = make_test_source(vec![], rep3);
        src3.on_drop_performed();
        src3.retire();
        let mut evs3 = Vec::new();
        crate::dnd::map_dnd_events(ctrl3.update(), &mut evs3);
        assert!(evs3.contains(&super::super::NativeEvent::OutboundDrag(
            crate::dnd::OutboundDragEvent::Finished(crate::dnd::OutboundDragOutcome::Indeterminate)
        )));

        let (_, rep4) = start_one();
        let src4_ptr = Box::into_raw(Box::new(make_test_source(vec![], rep4)));
        let mut sources = vec![src4_ptr];
        unsafe {
            (*src4_ptr).retire();
        }
        assert!(unsafe { (*src4_ptr).is_terminal() });
        unsafe extern "C" fn dummy_mf(
            _: *mut c_void,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> *mut c_void {
            std::ptr::null_mut()
        }
        assert!(sweep_outbound_sources(&mut sources, dummy_mf, false));
        assert!(sources.is_empty());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn drag_preview_rgba8_converts_to_premul_bgra8_for_drag_image() {
        let rgba = vec![
            255, 0, 0, 128, 255, 255, 255, 0, 10, 200, 240, 255, 200, 100, 50, 128,
        ];
        let bgra = rgba8_to_premul_bgra8(&rgba);
        assert_eq!(
            bgra,
            vec![
                0, 0, 128, 128, 0, 0, 0, 0, 240, 200, 10, 255, 25, 50, 100, 128,
            ]
        );
        let img = matari_audio_drag_and_drop::DragImage::new(2, 2, bgra)
            .expect("converted premultiplied BGRA8 must pass DragImage::new without Alpha error");
        assert_eq!(img.bitmap_size(), [2, 2]);
        assert_eq!(rgba8_to_premul_bgra8(&[1, 2, 3]).len(), 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_split_connection_forwards_lmb_release_and_synthetic_press() {
        let rel1 =
            x11rb::protocol::Event::ButtonRelease(x11rb::protocol::xproto::ButtonReleaseEvent {
                response_type: 5,
                detail: 1,
                sequence: 1,
                time: 42,
                root: 10,
                event: 20,
                child: 0,
                root_x: 300,
                root_y: 400,
                event_x: 120,
                event_y: 80,
                state: x11rb::protocol::xproto::KeyButMask::SHIFT,
                same_screen: true,
            });
        assert_eq!(x11_lmb_release_event(&rel1), Some((120.0, 80.0, 1)));
        let rel3 =
            x11rb::protocol::Event::ButtonRelease(x11rb::protocol::xproto::ButtonReleaseEvent {
                response_type: 5,
                detail: 3,
                sequence: 2,
                time: 43,
                root: 10,
                event: 20,
                child: 0,
                root_x: 300,
                root_y: 400,
                event_x: 120,
                event_y: 80,
                state: x11rb::protocol::xproto::KeyButMask::default(),
                same_screen: true,
            });
        assert_eq!(x11_lmb_release_event(&rel3), None);

        let btn = XButtonEvent {
            ev_type: 4,
            serial: 9,
            send_event: 0,
            display: std::ptr::null_mut(),
            window: 20,
            root: 10,
            subwindow: 0,
            time: 55,
            x: 12,
            y: 34,
            x_root: 112,
            y_root: 234,
            state: 4,
            button: 1,
            same_screen: 1,
        };
        match x11_synthetic_button_press(&btn) {
            x11rb::protocol::Event::ButtonPress(ev) => {
                assert_eq!(
                    (
                        ev.detail, ev.time, ev.root, ev.event, ev.event_x, ev.event_y, ev.root_x,
                        ev.root_y
                    ),
                    (1, 55, 10, 20, 12, 34, 112, 234)
                );
                assert!(ev.same_screen);
            }
            other => panic!("expected ButtonPress, got {other:?}"),
        }
        let rel = x11_synthetic_button_release(&btn);
        assert_eq!(x11_lmb_release_event(&rel), Some((12.0, 34.0, 4)));
    }
}
