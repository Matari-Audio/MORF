//! Zero-dependency native OS windowing, input, and pixel presentation (Linux X11/Wayland, Win32, AppKit, Headless).
use std::ffi::c_void;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ParentWindow {
    X11(u32), Wayland(usize), WaylandOnDisplay { display: usize, surface: usize },
    /// CLAP nested Wayland: a compositor `socket` the window owns, and a NUL-terminated embedding `token` address.
    WaylandNested { socket: i32, token: usize },
    Win32(usize), AppKit(usize), Headless,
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
    pub fn from_win32_hwnd(hwnd: *mut c_void) -> Self { Self::Win32(hwnd as usize) }
    pub fn from_ns_view(view: *mut c_void) -> Self { Self::AppKit(view as usize) }
    pub fn from_wl_surface(surface: *mut c_void) -> Self { Self::Wayland(surface as usize) }
    pub fn from_wl_display_and_surface(display: *mut c_void, surface: *mut c_void) -> Self { Self::WaylandOnDisplay { display: display as usize, surface: surface as usize } }
    /// From `RawWindowHandle::WaylandNested`: `token` is null or a C string valid for the `open` call.
    pub fn from_wayland_nested(socket: i32, token: *const std::ffi::c_char) -> Self { Self::WaylandNested { socket, token: token as usize } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowError { LibraryUnavailable(&'static str), DisplayOpenFailed, WindowCreateFailed, InvalidDimensions, PresentFailed }
impl fmt::Display for WindowError { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{self:?}") } }
impl std::error::Error for WindowError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeMods { pub shift: bool, pub ctrl: bool, pub alt: bool, pub meta: bool }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeKey { Char(char), Enter, Escape, Backspace, Delete, Tab, Left, Right, Up, Down, Home, End, PageUp, PageDown, Space, Unknown(u32) }

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NativeCursor { #[default] Default, Pointer, Text, Grab, Grabbing, EwResize, NsResize, NwseResize, NeswResize, Crosshair, Move, NotAllowed }

#[derive(Debug, Clone, PartialEq)]
pub enum NativeEvent {
    Resize(u32, u32), ScaleChanged(f64), PointerMove(f32, f32, NativeMods), PointerDown(u8, f32, f32, NativeMods),
    PointerUp(u8, f32, f32, NativeMods), PointerEnter, PointerLeave, Wheel(f32, f32, NativeMods),
    KeyDown { key: NativeKey, text: String, mods: NativeMods }, KeyUp { key: NativeKey, mods: NativeMods },
    /// A key the editor's [`crate::KeyClaims`] do not keep; the window already gave it to the host.
    /// `xkb` is `[keycode, keysym, modifier mask]` on Wayland, for the host's XKB key forwarding.
    KeyPassed { key: NativeKey, mods: NativeMods, pressed: bool, xkb: Option<[u32; 3]> },
    FocusChanged(bool), CloseRequested, Expose, OutboundDrag(crate::dnd::OutboundDragEvent),
}

#[derive(Clone, Debug)]
enum WakeInner {
    Headless(Arc<AtomicBool>),
    #[cfg(target_os = "linux")] EventFd(Arc<linux::WakeFd>),
    #[cfg(target_os = "windows")] Win32(Arc<win32::Win32Wake>),
    #[cfg(target_os = "macos")] AppKit(Arc<macos::MacWake>),
}

#[derive(Clone, Debug)]
pub struct WakeHandle(WakeInner);
impl WakeHandle {
    pub fn wake(&self) {
        match &self.0 {
            WakeInner::Headless(flag) => flag.store(true, Ordering::Release),
            #[cfg(target_os = "linux")] WakeInner::EventFd(fd) => fd.wake(),
            #[cfg(target_os = "windows")] WakeInner::Win32(ev) => ev.wake(),
            #[cfg(target_os = "macos")] WakeInner::AppKit(rl) => rl.wake(),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn rgba_to_bgra(rgba: &[u8], out: &mut Vec<u8>) {
    out.resize(rgba.len(), 0);
    for (s, d) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) { d.copy_from_slice(&[s[2], s[1], s[0], s[3]]); }
}

pub mod dock;
pub use dock::WindowOpenOptions;

#[cfg(not(target_arch = "wasm32"))]
mod dnd_outbound;
#[cfg(target_os = "linux")]
mod wayland_input;

#[cfg(target_os = "linux")]
mod linux {
    use super::{NativeCursor, NativeEvent, NativeKey, NativeMods, RawSurfaceHandle, WindowError, rgba_to_bgra};
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    pub(super) type Ptr = *mut c_void;

    #[repr(C, align(8))] struct XEventBuf([i32; 48]);
    const _: () = assert!(std::mem::align_of::<XEventBuf>() == 8);
    #[repr(C)] struct XAnyEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, window: c_ulong }
    #[repr(C)] #[allow(dead_code)] struct XWindowAttributes { x: c_int, y: c_int, width: c_int, height: c_int, _pad: [u64; 18] }
    #[repr(C)] struct XSetWindowAttributes { bg_pixmap: c_ulong, bg_pixel: c_ulong, border_pixmap: c_ulong, border_pixel: c_ulong, bit_gravity: c_int, win_gravity: c_int, backing_store: c_int, backing_planes: c_ulong, backing_pixel: c_ulong, save_under: c_int, event_mask: c_long, do_not_propagate_mask: c_long, override_redirect: c_int, colormap: c_ulong, cursor: c_ulong }
    #[repr(C)] #[allow(dead_code)] struct XImageFuncs { create_image: Ptr, destroy_image: Option<unsafe extern "C" fn(*mut XImage) -> c_int>, get_pixel: Ptr, put_pixel: Ptr, sub_image: Ptr, add_pixel: Ptr }
    #[repr(C)] #[allow(dead_code)] struct XImage { width: c_int, height: c_int, xoffset: c_int, format: c_int, data: *mut c_char, byte_order: c_int, bitmap_unit: c_int, bitmap_bit_order: c_int, bitmap_pad: c_int, depth: c_int, bytes_per_line: c_int, bits_per_pixel: c_int, red_mask: c_ulong, green_mask: c_ulong, blue_mask: c_ulong, obdata: *mut c_char, f: XImageFuncs }
    #[cfg(target_pointer_width = "64")] const _: () = assert!(std::mem::offset_of!(XImage, data) == 16 && std::mem::size_of::<XImage>() == 136);
    #[repr(C)] struct XSelectionRequestEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, owner: c_ulong, requestor: c_ulong, selection: c_ulong, target: c_ulong, property: c_ulong, time: c_ulong }
    #[repr(C)] struct XSelectionEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, requestor: c_ulong, selection: c_ulong, target: c_ulong, property: c_ulong, time: c_ulong }
    #[repr(C)] struct XPropertyEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, window: c_ulong, atom: c_ulong, time: c_ulong, state: c_int }
    #[repr(C)] struct XClientMessageEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, window: c_ulong, message_type: c_ulong, format: c_int, data: [c_long; 5] }
    #[repr(C)] struct XKeyEvent { ev_type: c_int, serial: c_ulong, send_event: c_int, display: Ptr, window: c_ulong, root: c_ulong, subwindow: c_ulong, time: c_ulong, x: c_int, y: c_int, x_root: c_int, y_root: c_int, state: c_uint, keycode: c_uint, same_screen: c_int }
    #[repr(C)] #[allow(dead_code)] struct XVisualInfo { visual: Ptr, visualid: c_ulong, screen: c_int, depth: c_int, class: c_int, red_mask: c_ulong, green_mask: c_ulong, blue_mask: c_ulong, colormap_size: c_int, bits_per_rgb: c_int }
    #[repr(C)] struct XSizeHints { flags: c_long, pad1: [c_int; 4], min_w: c_int, min_h: c_int, max_w: c_int, max_h: c_int, pad2: [c_int; 9] }
    #[repr(C)] struct XrrModeInfo { id: c_ulong, width: c_uint, height: c_uint, dot_clock: c_ulong, h_sync_start: c_uint, h_sync_end: c_uint, h_total: c_uint, h_skew: c_uint, v_sync_start: c_uint, v_sync_end: c_uint, v_total: c_uint, name: *mut c_char, name_len: c_uint, mode_flags: c_ulong }
    #[repr(C)] struct XrrScreenResources { timestamp: c_ulong, config_timestamp: c_ulong, ncrtc: c_int, crtcs: *mut c_ulong, noutput: c_int, outputs: *mut c_ulong, nmode: c_int, modes: *mut XrrModeInfo }
    #[repr(C)] struct XrrCrtcInfo { timestamp: c_ulong, x: c_int, y: c_int, width: c_uint, height: c_uint, mode: c_ulong, rotation: u16, noutput: c_int, outputs: *mut c_ulong, rotations: u16, npossible: c_int, possible: *mut c_ulong }
    #[repr(C)] #[allow(dead_code)] struct XrrOutputInfo { timestamp: c_ulong, crtc: c_ulong, name: *mut c_char, name_len: c_int, mm_width: c_ulong, mm_height: c_ulong, connection: u16, subpixel_order: u16, ncrtc: c_int, crtcs: *mut c_ulong, nclone: c_int, clones: *mut c_ulong, nmode: c_int, npreferred: c_int, modes: *mut c_ulong }

    unsafe extern "C" {
        pub(super) fn dlopen(f: *const c_char, flags: c_int) -> Ptr;
        pub(super) fn dlsym(h: Ptr, s: *const c_char) -> Ptr;
        pub(super) fn dlclose(h: Ptr) -> c_int;
        pub(super) fn syscall(num: c_long, ...) -> c_long;
        fn ftruncate(fd: c_int, length: c_long) -> c_int;
        pub(super) fn mmap(addr: Ptr, length: usize, prot: c_int, flags: c_int, fd: c_int, offset: c_long) -> Ptr;
        pub(super) fn munmap(addr: Ptr, length: usize) -> c_int;
        pub(super) fn close(fd: c_int) -> c_int;
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn unlink(path: *const c_char) -> c_int;
        fn getpid() -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn eventfd(initval: c_uint, flags: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    #[repr(C)] struct PollFd { fd: c_int, events: i16, revents: i16 }
    const POLLIN: i16 = 0x0001;
    const POLLERR: i16 = 0x0008;
    const POLLHUP: i16 = 0x0010;
    const EFD_NONBLOCK_CLOEXEC: c_int = 0x80800;

    #[derive(Debug)]
    pub(super) struct WakeFd { fd: c_int, pending: AtomicBool }
    impl WakeFd {
        pub(super) fn new() -> Self { Self { fd: unsafe { eventfd(0, EFD_NONBLOCK_CLOEXEC) }, pending: AtomicBool::new(false) } }
        pub(super) fn raw(&self) -> c_int { self.fd }
        /// One `write` per drain: repeat wakes (an audio thread every block) are an atomic swap, not a syscall.
        pub(super) fn wake(&self) { if self.fd >= 0 && !self.pending.swap(true, Ordering::AcqRel) { let v: u64 = 1; let _ = unsafe { write(self.fd, (&v as *const u64).cast(), 8) }; } }
        /// Returns the number of writes consumed. Clears the gate after the read, so a wake racing it only skips its
        /// write; the tick that follows a drain sees that change anyway.
        pub(super) fn drain(&self) -> u64 {
            let mut v: u64 = 0;
            if self.fd >= 0 { let _ = unsafe { read(self.fd, (&mut v as *mut u64).cast(), 8) }; }
            self.pending.store(false, Ordering::Release);
            v
        }
    }
    impl Drop for WakeFd { fn drop(&mut self) { if self.fd >= 0 { unsafe { close(self.fd) }; self.fd = -1; } } }

    pub(super) fn poll_two_fds(primary: c_int, wake: &WakeFd, timeout_ms: Option<u32>) -> (bool, bool, bool) {
        let wfd = wake.raw();
        if primary < 0 && wfd < 0 { return (false, false, false); }
        let deadline = timeout_ms.map(|m| std::time::Instant::now() + std::time::Duration::from_millis(u64::from(m)));
        loop {
            let timeout = deadline.map_or(-1, |dl| dl.saturating_duration_since(std::time::Instant::now()).as_millis().min(c_int::MAX as u128) as c_int);
            let mut pfds = [PollFd { fd: primary, events: POLLIN, revents: 0 }, PollFd { fd: wfd, events: POLLIN, revents: 0 }];
            let (ptr, nfds) = match (primary >= 0, wfd >= 0) {
                (true, true) => (pfds.as_mut_ptr(), 2),
                (true, false) => (pfds.as_mut_ptr(), 1),
                (false, true) => (unsafe { pfds.as_mut_ptr().add(1) }, 1),
                (false, false) => return (false, false, false),
            };
            let rc = unsafe { poll(ptr, nfds, timeout) };
            if rc < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(4) && !deadline.is_some_and(|dl| std::time::Instant::now() >= dl) { continue; }
                return (false, false, false);
            }
            if rc == 0 { return (false, false, false); }
            let p_disc = primary >= 0 && (pfds[0].revents & (POLLHUP | POLLERR)) != 0;
            let p_ok = primary >= 0 && (pfds[0].revents & POLLIN) != 0 && !p_disc;
            let w_ok = wfd >= 0 && (pfds[1].revents & POLLIN) != 0;
            if w_ok { wake.drain(); }
            return (p_ok, w_ok, p_disc);
        }
    }

    pub(super) fn poll_many_fds(fds: &[c_int], wake: &WakeFd, timeout_ms: Option<u32>) -> bool {
        let wfd = wake.raw();
        let mut pfds = Vec::with_capacity(fds.len() + usize::from(wfd >= 0));
        for &fd in fds {
            if fd >= 0 && !pfds.iter().any(|p: &PollFd| p.fd == fd) { pfds.push(PollFd { fd, events: POLLIN, revents: 0 }); }
        }
        let wake_idx = if wfd >= 0 { pfds.push(PollFd { fd: wfd, events: POLLIN, revents: 0 }); Some(pfds.len() - 1) } else { None };
        if pfds.is_empty() { return false; }
        let deadline = timeout_ms.map(|m| std::time::Instant::now() + std::time::Duration::from_millis(u64::from(m)));
        loop {
            let timeout = deadline.map_or(-1, |dl| dl.saturating_duration_since(std::time::Instant::now()).as_millis().min(c_int::MAX as u128) as c_int);
            let rc = unsafe { poll(pfds.as_mut_ptr(), pfds.len() as c_ulong, timeout) };
            if rc < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(4) && !deadline.is_some_and(|dl| std::time::Instant::now() >= dl) { continue; }
                return false;
            }
            if rc == 0 { return false; }
            if let Some(i) = wake_idx && (pfds[i].revents & POLLIN) != 0 { wake.drain(); }
            return true;
        }
    }

    unsafe fn probe_lib(lib: &[u8], syms: &[&[u8]]) -> bool {
        let h = unsafe { dlopen(lib.as_ptr().cast(), 1) };
        if h.is_null() { return false; }
        let ok = syms.iter().all(|s| !unsafe { dlsym(h, s.as_ptr().cast()) }.is_null());
        unsafe { dlclose(h) };
        ok
    }
    pub fn probe_linux_display_libs() -> (bool, bool, bool) {
        unsafe { (probe_lib(b"libX11.so.6\0", &[b"XOpenDisplay\0", b"XCloseDisplay\0"]), probe_lib(b"libxcb.so.1\0", &[b"xcb_connect\0", b"xcb_disconnect\0"]), probe_lib(b"libwayland-client.so.0\0", &[b"wl_display_connect\0", b"wl_display_disconnect\0"])) }
    }

    macro_rules! sym { ($h:expr, $n:literal, $t:ty) => {{ let p = unsafe { dlsym($h, concat!($n, "\0").as_ptr().cast()) }; if p.is_null() { unsafe { dlclose($h) }; return Err(WindowError::LibraryUnavailable($n)); } unsafe { std::mem::transmute::<Ptr, $t>(p) } }}; }
    macro_rules! opt_sym { ($h:expr, $n:literal, $t:ty) => {{ let p = unsafe { dlsym($h, concat!($n, "\0").as_ptr().cast()) }; if p.is_null() { None } else { Some(unsafe { std::mem::transmute::<Ptr, $t>(p) }) } }}; }
    macro_rules! iface_sym { ($h:expr, $n:literal) => {{ let p = unsafe { dlsym($h, concat!($n, "\0").as_ptr().cast()) }; if p.is_null() { unsafe { dlclose($h) }; return Err(WindowError::LibraryUnavailable($n)); } p.cast_const() }}; }

    fn x11_mods(state: i32) -> NativeMods { NativeMods { shift: (state & 1) != 0, ctrl: (state & 4) != 0, alt: (state & 8) != 0, meta: (state & 64) != 0 } }
    pub(super) fn x11_keysym(ks: c_ulong, text: &str) -> NativeKey {
        match ks {
            0xFF0D | 0xFF8D => NativeKey::Enter, 0xFF1B => NativeKey::Escape, 0xFF08 => NativeKey::Backspace,
            0xFFFF | 0xFF9F => NativeKey::Delete, 0xFF09 | 0xFE20 => NativeKey::Tab, 0xFF51 | 0xFF96 => NativeKey::Left,
            0xFF53 | 0xFF98 => NativeKey::Right, 0xFF52 | 0xFF97 => NativeKey::Up, 0xFF54 | 0xFF99 => NativeKey::Down,
            0xFF50 | 0xFF95 => NativeKey::Home, 0xFF57 | 0xFF9C => NativeKey::End, 0xFF55 | 0xFF9A => NativeKey::PageUp,
            0xFF56 | 0xFF9B => NativeKey::PageDown, 0x0020 => NativeKey::Space,
            0x0021..=0x007E | 0x00A0..=0x00FF => char::from_u32(ks as u32).map_or(NativeKey::Unknown(ks as u32), NativeKey::Char),
            0x0100_0000..=0x0110_FFFF => char::from_u32((ks - 0x0100_0000) as u32).map_or(NativeKey::Unknown(ks as u32), NativeKey::Char),
            _ => text.chars().next().map_or(NativeKey::Unknown(ks as u32), NativeKey::Char),
        }
    }
    fn parse_xft_dpi(rm: *const c_char) -> f64 {
        if rm.is_null() { return 1.0; }
        let Ok(s) = unsafe { CStr::from_ptr(rm) }.to_str() else { return 1.0; };
        for line in s.lines() {
            if let Some(rest) = line.trim().strip_prefix("Xft.dpi:") && let Ok(dpi) = rest.trim().parse::<f64>() && dpi.is_finite() && dpi > 0.0 {
                return (dpi / 96.0).clamp(1.0, 4.0);
            }
        }
        1.0
    }
    fn x11_key_to_keysym(key: NativeKey) -> c_ulong {
        match key {
            NativeKey::Enter => 0xFF0D, NativeKey::Escape => 0xFF1B, NativeKey::Backspace => 0xFF08, NativeKey::Delete => 0xFFFF,
            NativeKey::Tab => 0xFF09, NativeKey::Left => 0xFF51, NativeKey::Up => 0xFF52, NativeKey::Right => 0xFF53,
            NativeKey::Down => 0xFF54, NativeKey::Home => 0xFF50, NativeKey::End => 0xFF57, NativeKey::PageUp => 0xFF55,
            NativeKey::PageDown => 0xFF56, NativeKey::Space => 0x0020, NativeKey::Unknown(raw) => c_ulong::from(raw),
            NativeKey::Char(c) => { let u = c as u32; c_ulong::from(if (0x20..=0x7E).contains(&u) || (0xA0..=0xFF).contains(&u) { u } else { 0x0100_0000 + u }) }
        }
    }
    fn query_xrandr_refresh_hz(dpy: Ptr, root: c_ulong) -> f64 {
        let lib = unsafe { dlopen(c"libXrandr.so.2".as_ptr(), 1) };
        if lib.is_null() { return 60.0; }
        let get_res_cur: Option<unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources> = opt_sym!(lib, "XRRGetScreenResourcesCurrent", unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources);
        let get_res: Option<unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources> = opt_sym!(lib, "XRRGetScreenResources", unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources);
        let free_res: Option<unsafe extern "C" fn(*mut XrrScreenResources)> = opt_sym!(lib, "XRRFreeScreenResources", unsafe extern "C" fn(*mut XrrScreenResources));
        let get_crtc: Option<unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo> = opt_sym!(lib, "XRRGetCrtcInfo", unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo);
        let free_crtc: Option<unsafe extern "C" fn(*mut XrrCrtcInfo)> = opt_sym!(lib, "XRRFreeCrtcInfo", unsafe extern "C" fn(*mut XrrCrtcInfo));
        let mut hz = 60.0;
        if let (Some(fr), Some(gc), Some(fc)) = (free_res, get_crtc, free_crtc) {
            let res = get_res_cur.map_or(null_mut(), |f| unsafe { f(dpy, root) });
            let res = if res.is_null() { get_res.map_or(null_mut(), |f| unsafe { f(dpy, root) }) } else { res };
            if !res.is_null() {
                unsafe {
                    let crtcs = if (*res).ncrtc > 0 && !(*res).crtcs.is_null() { std::slice::from_raw_parts((*res).crtcs, (*res).ncrtc as usize) } else { &[] };
                    let modes = if (*res).nmode > 0 && !(*res).modes.is_null() { std::slice::from_raw_parts((*res).modes, (*res).nmode as usize) } else { &[] };
                    'outer: for &crtc in crtcs {
                        let ci = gc(dpy, res, crtc);
                        if !ci.is_null() {
                            let (mode_id, active) = ((*ci).mode, (*ci).mode != 0 && (*ci).width > 0 && (*ci).height > 0);
                            fc(ci);
                            if active && let Some(m) = modes.iter().find(|m| m.id == mode_id) && m.h_total > 0 && m.v_total > 0 && m.dot_clock > 0 {
                                let mut rate = (m.dot_clock as f64) / ((m.h_total as f64) * (m.v_total as f64));
                                if (m.mode_flags & 0x10) != 0 { rate *= 2.0; }
                                if (m.mode_flags & 0x20) != 0 { rate *= 0.5; }
                                if rate.is_finite() && (20.0..=1000.0).contains(&rate) { hz = rate; break 'outer; }
                            }
                        }
                    }
                    fr(res);
                }
            }
        }
        // Never dlclose libXrandr: the XRR calls registered extension hooks on `dpy`, and XCloseDisplay
        // runs them later. Unloading here made every editor close segfault in a host without its own libXrandr.
        hz
    }
    struct X11Monitor { name: String, rect: (i32, i32, u32, u32), primary: bool }
    fn query_xrandr_monitors(dpy: Ptr, root: c_ulong) -> Vec<X11Monitor> {
        let mut out = Vec::new();
        let lib = unsafe { dlopen(c"libXrandr.so.2".as_ptr(), 1) };
        if lib.is_null() { return out; }
        let get_res_cur = opt_sym!(lib, "XRRGetScreenResourcesCurrent", unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources);
        let get_res = opt_sym!(lib, "XRRGetScreenResources", unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources);
        let free_res = opt_sym!(lib, "XRRFreeScreenResources", unsafe extern "C" fn(*mut XrrScreenResources));
        let get_out = opt_sym!(lib, "XRRGetOutputInfo", unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrOutputInfo);
        let free_out = opt_sym!(lib, "XRRFreeOutputInfo", unsafe extern "C" fn(*mut XrrOutputInfo));
        let get_crtc = opt_sym!(lib, "XRRGetCrtcInfo", unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo);
        let free_crtc = opt_sym!(lib, "XRRFreeCrtcInfo", unsafe extern "C" fn(*mut XrrCrtcInfo));
        let get_primary = opt_sym!(lib, "XRRGetOutputPrimary", unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong);
        let (Some(fr), Some(go), Some(fo), Some(gc), Some(fc)) = (free_res, get_out, free_out, get_crtc, free_crtc) else { return out; };
        let res = get_res_cur.map_or(null_mut(), |f| unsafe { f(dpy, root) });
        let res = if res.is_null() { get_res.map_or(null_mut(), |f| unsafe { f(dpy, root) }) } else { res };
        if res.is_null() { return out; }
        let primary = get_primary.map_or(0, |f| unsafe { f(dpy, root) });
        unsafe {
            let outputs = if (*res).noutput > 0 && !(*res).outputs.is_null() { std::slice::from_raw_parts((*res).outputs, (*res).noutput as usize) } else { &[] };
            for &oid in outputs {
                let oi = go(dpy, res, oid);
                if oi.is_null() { continue; }
                if (*oi).crtc != 0 && (*oi).connection == 0 {
                    let name = if !(*oi).name.is_null() && (*oi).name_len > 0 {
                        String::from_utf8_lossy(std::slice::from_raw_parts((*oi).name.cast::<u8>(), (*oi).name_len as usize)).into_owned()
                    } else { String::new() };
                    let ci = gc(dpy, res, (*oi).crtc);
                    if !ci.is_null() {
                        if (*ci).width > 0 && (*ci).height > 0 {
                            out.push(X11Monitor { name, rect: ((*ci).x, (*ci).y, (*ci).width, (*ci).height), primary: oid == primary });
                        }
                        fc(ci);
                    }
                }
                fo(oi);
            }
            fr(res);
        }
        out
    }
    const XA_STRING: c_ulong = 31;
    const MAX_X11_CLIPBOARD_BYTES: usize = 1024 * 1024;

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub(super) struct X11ClipboardAtoms {
        pub(super) utf8_string: c_ulong,
        pub(super) string: c_ulong,
        pub(super) text_plain_utf8: c_ulong,
        pub(super) incr: c_ulong,
    }

    pub(super) fn is_supported_x11_text_type(actual_type: c_ulong, atoms: X11ClipboardAtoms) -> bool {
        actual_type != 0
            && ((atoms.utf8_string != 0 && actual_type == atoms.utf8_string)
                || (atoms.text_plain_utf8 != 0 && actual_type == atoms.text_plain_utf8)
                || (atoms.string != 0 && actual_type == atoms.string))
    }

    pub(super) fn decode_x11_clipboard_bytes(actual_type: c_ulong, actual_fmt: c_int, bytes: &[u8], atoms: X11ClipboardAtoms) -> Option<String> {
        if actual_fmt != 8 || actual_type == 0 || bytes.is_empty() {
            return None;
        }
        if (atoms.utf8_string != 0 && actual_type == atoms.utf8_string)
            || (atoms.text_plain_utf8 != 0 && actual_type == atoms.text_plain_utf8)
        {
            String::from_utf8(bytes.to_vec()).ok()
        } else if atoms.string != 0 && actual_type == atoms.string {
            Some(bytes.iter().copied().map(char::from).collect())
        } else {
            None
        }
    }

    pub(super) struct IncrAssembler {
        buf: Vec<u8>,
        actual_type: Option<c_ulong>,
        atoms: X11ClipboardAtoms,
    }

    impl IncrAssembler {
        pub(super) fn new(atoms: X11ClipboardAtoms) -> Self {
            Self { buf: Vec::new(), actual_type: None, atoms }
        }
        pub(super) fn push_chunk(&mut self, actual_type: c_ulong, actual_fmt: c_int, chunk: &[u8]) -> Result<bool, ()> {
            if chunk.is_empty() {
                return Ok(false);
            }
            if actual_fmt != 8 {
                return Err(());
            }
            if let Some(prev) = self.actual_type {
                if actual_type != prev {
                    return Err(());
                }
            } else if is_supported_x11_text_type(actual_type, self.atoms) {
                self.actual_type = Some(actual_type);
            } else {
                return Err(());
            }
            if self.buf.len().saturating_add(chunk.len()) > MAX_X11_CLIPBOARD_BYTES {
                return Err(());
            }
            self.buf.extend_from_slice(chunk);
            Ok(true)
        }
        pub(super) fn finish(self) -> Option<String> {
            decode_x11_clipboard_bytes(self.actual_type?, 8, &self.buf, self.atoms)
        }
    }

    type XErrorHandler = Option<unsafe extern "C" fn(Ptr, Ptr) -> c_int>;
    static X11_ERR_LOCK: Mutex<()> = Mutex::new(());
    unsafe extern "C" fn x11_ignore_error(_dpy: Ptr, _ev: Ptr) -> c_int { 0 }

    /// `XGetWindowProperty`, resolved at runtime from libX11.
    type XGetWindowPropertyFn = unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_long, c_long, c_int, c_ulong, *mut c_ulong, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut u8) -> c_int;
    pub(super) struct X11Window {
        lib: Ptr, dpy: Ptr, screen: c_int, win: c_ulong, parent: c_ulong, root_win: c_ulong, gc: Ptr, visual: Ptr, depth: c_uint, colormap: c_ulong,
        scale: f64, refresh_hz: f64, cur_w: u32, cur_h: u32, wake: Arc<WakeFd>, bgra: Vec<u8>, clipboard: Option<String>,
        atom_clipboard: c_ulong, atom_utf8: c_ulong, atom_text_plain_utf8: c_ulong, atom_incr: c_ulong, atom_targets: c_ulong, atom_atom: c_ulong, atom_prop: c_ulong, atom_rm: c_ulong,
        atom_workarea: c_ulong, atom_net_wm_name: c_ulong, atom_wm_protocols: c_ulong, atom_wm_delete: c_ulong,
        atom_strut_partial: c_ulong, atom_strut: c_ulong,
        dock_options: Option<crate::shell::DockOptions>, dock_reserved: bool, granted_backdrop: crate::Backdrop,
        dock_monitor_rect: (i32, i32, u32, u32), dock_root_size: (u32, u32), pending_dock_resize: Option<(u32, u32)>,
        xdnd: [c_ulong; 10], xdnd_src: c_ulong, xdnd_has_uri: bool, file_drops: Vec<crate::dnd::InboundDropEvent>, pub(super) cur_cursor: c_ulong, last_cursor: Option<NativeCursor>,
        last_input_time: u32, last_press: Option<matari_audio_drag_and_drop::X11PointerEvent>,
        x11rb_conn: Option<Box<x11rb::rust_connection::RustConnection>>, outbound_drag: Option<matari_audio_drag_and_drop::X11Session>,
        disconnected: bool, close_pending: bool, keys: crate::keys::KeyGate,
        pending: unsafe extern "C" fn(Ptr) -> c_int, next_event: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
        create_image: unsafe extern "C" fn(Ptr, Ptr, c_uint, c_int, c_int, *mut c_char, c_uint, c_uint, c_int, c_int) -> *mut XImage,
        put_image: unsafe extern "C" fn(Ptr, c_ulong, Ptr, *mut XImage, c_int, c_int, c_int, c_int, c_uint, c_uint) -> c_int,
        flush: unsafe extern "C" fn(Ptr) -> c_int, resize_win: unsafe extern "C" fn(Ptr, c_ulong, c_uint, c_uint) -> c_int,
        move_resize_win: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int>,
        map_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int, unmap_win: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
        free_gc: unsafe extern "C" fn(Ptr, Ptr) -> c_int, destroy_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int,
        close_dpy: unsafe extern "C" fn(Ptr) -> c_int, connection_number: unsafe extern "C" fn(Ptr) -> c_int,
        get_attrs: Option<unsafe extern "C" fn(Ptr, c_ulong, *mut XWindowAttributes) -> c_int>,
        lookup_string: Option<unsafe extern "C" fn(Ptr, *mut c_char, c_int, *mut c_ulong, Ptr) -> c_int>,
        set_input_focus: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_ulong) -> c_int>,
        set_error_handler: Option<unsafe extern "C" fn(XErrorHandler) -> XErrorHandler>,
        sync: Option<unsafe extern "C" fn(Ptr, c_int) -> c_int>,
        set_sel_owner: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong) -> c_int>,
        get_sel_owner: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong>,
        convert_sel: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int>,
        change_prop: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int>,
        delete_prop: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int>,
        get_win_prop: Option<XGetWindowPropertyFn>,
        xfree: Option<unsafe extern "C" fn(Ptr) -> c_int>,
        send_event: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_long, Ptr) -> c_int>,
        check_typed_win_event: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, Ptr) -> c_int>,
        keysym_to_keycode: Option<unsafe extern "C" fn(Ptr, c_ulong) -> u8>,
        rm_string: Option<unsafe extern "C" fn(Ptr) -> *const c_char>,
        translate_coords: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_int, c_int, *mut c_int, *mut c_int, *mut c_ulong) -> c_int>,
        create_font_cursor: Option<unsafe extern "C" fn(Ptr, c_uint) -> c_ulong>,
        define_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int>,
        undefine_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
        free_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
        ungrab_pointer: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
    }
    impl std::fmt::Debug for X11Window { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("X11Window").field("win", &self.win).field("scale", &self.scale).field("refresh_hz", &self.refresh_hz).finish() } }
    impl X11Window {
        pub(super) fn open_with_options(parent_xid: u32, w: u32, h: u32, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
            let mut win = Self::open_inner(parent_xid, (0, 0), w, h, parent_xid == 0 && options.backdrop >= crate::Backdrop::Translucent, options.dock.as_ref())?;
            if parent_xid == 0 && options.backdrop != crate::Backdrop::Opaque { let _ = win.set_backdrop(options.backdrop); }
            Ok(win)
        }
        pub(super) fn granted_backdrop(&self) -> crate::Backdrop { self.granted_backdrop }
        pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
            if self.depth < 32 { self.granted_backdrop = crate::Backdrop::Opaque; return crate::Backdrop::Opaque; }
            let granted = crate::Backdrop::grant(requested, self.window_caps());
            let blur = self.intern(b"_KDE_NET_WM_BLUR_BEHIND_REGION\0");
            if blur != 0 {
                if granted == crate::Backdrop::Frosted && let Some(cp) = self.change_prop {
                    unsafe { cp(self.dpy, self.win, blur, 6, 32, 0, null(), 0) };
                } else if granted != crate::Backdrop::Frosted && let Some(dp) = self.delete_prop {
                    unsafe { dp(self.dpy, self.win, blur) };
                }
                unsafe { (self.flush)(self.dpy) };
            }
            self.granted_backdrop = granted;
            granted
        }
        fn open_inner(parent_xid: u32, mut pos: (i32, i32), mut w: u32, mut h: u32, argb32: bool, dock: Option<&crate::shell::DockOptions>) -> Result<Self, WindowError> {
            let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 1) };
            if lib.is_null() { return Err(WindowError::LibraryUnavailable("libX11.so.6")); }
            let (open_dpy, default_root, default_screen) = (sym!(lib, "XOpenDisplay", unsafe extern "C" fn(*const c_char) -> Ptr), sym!(lib, "XDefaultRootWindow", unsafe extern "C" fn(Ptr) -> c_ulong), sym!(lib, "XDefaultScreen", unsafe extern "C" fn(Ptr) -> c_int));
            let (default_depth, default_visual) = (sym!(lib, "XDefaultDepth", unsafe extern "C" fn(Ptr, c_int) -> c_int), sym!(lib, "XDefaultVisual", unsafe extern "C" fn(Ptr, c_int) -> Ptr));
            let create_win = sym!(lib, "XCreateSimpleWindow", unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> c_ulong);
            let create_window = opt_sym!(lib, "XCreateWindow", unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint, c_uint, c_int, c_uint, Ptr, c_ulong, *mut XSetWindowAttributes) -> c_ulong);
            let match_visual = opt_sym!(lib, "XMatchVisualInfo", unsafe extern "C" fn(Ptr, c_int, c_int, c_int, *mut XVisualInfo) -> c_int);
            let create_cmap = opt_sym!(lib, "XCreateColormap", unsafe extern "C" fn(Ptr, c_ulong, Ptr, c_int) -> c_ulong);
            let free_cmap = opt_sym!(lib, "XFreeColormap", unsafe extern "C" fn(Ptr, c_ulong) -> c_int);
            let (select_input, map_win, create_gc, free_gc) = (sym!(lib, "XSelectInput", unsafe extern "C" fn(Ptr, c_ulong, c_long) -> c_int), sym!(lib, "XMapWindow", unsafe extern "C" fn(Ptr, c_ulong) -> c_int), sym!(lib, "XCreateGC", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, Ptr) -> Ptr), sym!(lib, "XFreeGC", unsafe extern "C" fn(Ptr, Ptr) -> c_int));
            let unmap_win = opt_sym!(lib, "XUnmapWindow", unsafe extern "C" fn(Ptr, c_ulong) -> c_int);
            let (pending, next_event, flush) = (sym!(lib, "XPending", unsafe extern "C" fn(Ptr) -> c_int), sym!(lib, "XNextEvent", unsafe extern "C" fn(Ptr, Ptr) -> c_int), sym!(lib, "XFlush", unsafe extern "C" fn(Ptr) -> c_int));
            let create_image = sym!(lib, "XCreateImage", unsafe extern "C" fn(Ptr, Ptr, c_uint, c_int, c_int, *mut c_char, c_uint, c_uint, c_int, c_int) -> *mut XImage);
            let put_image = sym!(lib, "XPutImage", unsafe extern "C" fn(Ptr, c_ulong, Ptr, *mut XImage, c_int, c_int, c_int, c_int, c_uint, c_uint) -> c_int);
            let (resize_win, destroy_win, close_dpy, connection_number) = (sym!(lib, "XResizeWindow", unsafe extern "C" fn(Ptr, c_ulong, c_uint, c_uint) -> c_int), sym!(lib, "XDestroyWindow", unsafe extern "C" fn(Ptr, c_ulong) -> c_int), sym!(lib, "XCloseDisplay", unsafe extern "C" fn(Ptr) -> c_int), sym!(lib, "XConnectionNumber", unsafe extern "C" fn(Ptr) -> c_int));
            let move_resize_win = opt_sym!(lib, "XMoveResizeWindow", unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int);
            let get_attrs = opt_sym!(lib, "XGetWindowAttributes", unsafe extern "C" fn(Ptr, c_ulong, *mut XWindowAttributes) -> c_int);
            let change_attrs = opt_sym!(lib, "XChangeWindowAttributes", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, *mut XSetWindowAttributes) -> c_int);
            let rm_string = opt_sym!(lib, "XResourceManagerString", unsafe extern "C" fn(Ptr) -> *const c_char);
            let lookup_string = opt_sym!(lib, "XLookupString", unsafe extern "C" fn(Ptr, *mut c_char, c_int, *mut c_ulong, Ptr) -> c_int);
            let set_input_focus = opt_sym!(lib, "XSetInputFocus", unsafe extern "C" fn(Ptr, c_ulong, c_int, c_ulong) -> c_int);
            let set_error_handler = opt_sym!(lib, "XSetErrorHandler", unsafe extern "C" fn(XErrorHandler) -> XErrorHandler);
            let sync = opt_sym!(lib, "XSync", unsafe extern "C" fn(Ptr, c_int) -> c_int);
            let intern_atom = opt_sym!(lib, "XInternAtom", unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_ulong);
            let set_sel_owner = opt_sym!(lib, "XSetSelectionOwner", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong) -> c_int);
            let get_sel_owner = opt_sym!(lib, "XGetSelectionOwner", unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong);
            let convert_sel = opt_sym!(lib, "XConvertSelection", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int);
            let change_prop = opt_sym!(lib, "XChangeProperty", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int);
            let delete_prop = opt_sym!(lib, "XDeleteProperty", unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int);
            let get_win_prop = opt_sym!(lib, "XGetWindowProperty", XGetWindowPropertyFn);
            let xfree = opt_sym!(lib, "XFree", unsafe extern "C" fn(Ptr) -> c_int);
            let send_event = opt_sym!(lib, "XSendEvent", unsafe extern "C" fn(Ptr, c_ulong, c_int, c_long, Ptr) -> c_int);
            let check_typed_win_event = opt_sym!(lib, "XCheckTypedWindowEvent", unsafe extern "C" fn(Ptr, c_ulong, c_int, Ptr) -> c_int);
            let keysym_to_keycode = opt_sym!(lib, "XKeysymToKeycode", unsafe extern "C" fn(Ptr, c_ulong) -> u8);
            let translate_coords = opt_sym!(lib, "XTranslateCoordinates", unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_int, c_int, *mut c_int, *mut c_int, *mut c_ulong) -> c_int);
            let create_font_cursor = opt_sym!(lib, "XCreateFontCursor", unsafe extern "C" fn(Ptr, c_uint) -> c_ulong);
            let define_cursor = opt_sym!(lib, "XDefineCursor", unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int);
            let undefine_cursor = opt_sym!(lib, "XUndefineCursor", unsafe extern "C" fn(Ptr, c_ulong) -> c_int);
            let free_cursor = opt_sym!(lib, "XFreeCursor", unsafe extern "C" fn(Ptr, c_ulong) -> c_int);
            let ungrab_pointer = opt_sym!(lib, "XUngrabPointer", unsafe extern "C" fn(Ptr, c_ulong) -> c_int);

            let dpy = unsafe { open_dpy(null()) };
            if dpy.is_null() { unsafe { dlclose(lib) }; return Err(WindowError::DisplayOpenFailed); }
            let screen = unsafe { default_screen(dpy) };
            let (mut depth, mut visual, mut colormap) = (c_uint::try_from(unsafe { default_depth(dpy, screen) }).unwrap_or(24), unsafe { default_visual(dpy, screen) }, 0 as c_ulong);
            let scale = rm_string.map_or(1.0, |f| parse_xft_dpi(unsafe { f(dpy) }));
            let root_win = unsafe { default_root(dpy) };
            let refresh_hz = query_xrandr_refresh_hz(dpy, root_win);
            let intern = |name: &[u8]| intern_atom.map_or(0, |f| unsafe { f(dpy, name.as_ptr().cast(), 0) });
            let (atom_clipboard, atom_utf8, atom_text_plain_utf8, atom_incr, atom_targets, atom_atom, atom_prop, atom_rm) = (
                intern(b"CLIPBOARD\0"), intern(b"UTF8_STRING\0"), intern(b"text/plain;charset=utf-8\0"), intern(b"INCR\0"),
                intern(b"TARGETS\0"), intern(b"ATOM\0"), intern(b"MORF_CLIPBOARD\0"), intern(b"RESOURCE_MANAGER\0"),
            );
            let (atom_workarea, atom_net_wm_name, atom_wm_protocols, atom_wm_delete) = (
                intern(b"_NET_WORKAREA\0"), intern(b"_NET_WM_NAME\0"), intern(b"WM_PROTOCOLS\0"), intern(b"WM_DELETE_WINDOW\0"),
            );
            let (atom_strut_partial, atom_strut) = (intern(b"_NET_WM_STRUT_PARTIAL\0"), intern(b"_NET_WM_STRUT\0"));
            let xdnd = [
                intern(b"XdndAware\0"), intern(b"XdndEnter\0"), intern(b"XdndPosition\0"), intern(b"XdndLeave\0"), intern(b"XdndDrop\0"),
                intern(b"XdndStatus\0"), intern(b"XdndFinished\0"), intern(b"XdndSelection\0"), intern(b"XdndActionCopy\0"), intern(b"text/uri-list\0"),
            ];
            let parent = c_ulong::from(parent_xid);
            let (mut dock_options, mut dock_reserved, mut dock_monitor_rect, mut dock_root_size) = (None, false, (0, 0, w, h), (w, h));
            let mut dock_struts: Option<([u32; 12], [u32; 4])> = None;
            if parent == 0 && let Some(opts) = dock {
                let clamped = crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
                if let Some(ga) = get_attrs {
                    let mut rattrs: XWindowAttributes = unsafe { std::mem::zeroed() };
                    if unsafe { ga(dpy, root_win, &mut rattrs) } != 0 && rattrs.width > 0 && rattrs.height > 0 {
                        dock_root_size = (rattrs.width as u32, rattrs.height as u32);
                    }
                }
                let monitors = query_xrandr_monitors(dpy, root_win);
                dock_monitor_rect = clamped.output.as_deref()
                    .and_then(|name| monitors.iter().find(|m| m.name == name))
                    .or_else(|| monitors.iter().find(|m| m.primary))
                    .or_else(|| monitors.first())
                    .map_or((0, 0, dock_root_size.0, dock_root_size.1), |m| m.rect);
                match super::dock::x11_dock_geometry_and_strut(clamped.edge, clamped.thickness_px, dock_monitor_rect, dock_root_size, true) {
                    Ok(((px, py, pw, ph), partial, strut)) => { pos = (px, py); w = pw; h = ph; dock_reserved = true; dock_struts = Some((partial, strut)); }
                    Err(_) => { let (px, py, pw, ph) = super::dock::x11_fallback_dock_rect(clamped.edge, clamped.thickness_px, dock_monitor_rect); pos = (px, py); w = pw; h = ph; }
                }
                dock_options = Some(clamped);
            }
            let root = if parent != 0 {
                if let Some(ga) = get_attrs {
                    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
                    if unsafe { ga(dpy, parent, &mut attrs) } != 0 && attrs.width > 0 && attrs.height > 0 { (w, h) = (attrs.width as u32, attrs.height as u32); }
                }
                parent
            } else { root_win };
            let cm_name = format!("_NET_WM_CM_S{screen}\0");
            let cm_atom = intern(cm_name.as_bytes());
            let has_cm = cm_atom != 0 && get_sel_owner.is_some_and(|gso| unsafe { gso(dpy, cm_atom) } != 0);
            let want_argb32 = parent == 0 && (argb32 || has_cm);
            let win = if want_argb32 && let (Some(cw), Some(mv), Some(cc)) = (create_window, match_visual, create_cmap) {
                let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                if unsafe { mv(dpy, screen, 32, 4, &mut vi) } != 0 && !vi.visual.is_null() {
                    colormap = unsafe { cc(dpy, root_win, vi.visual, 0) };
                    (depth, visual) = (32, vi.visual);
                    let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
                    (swa.colormap, swa.border_pixel, swa.bg_pixel, swa.bit_gravity) = (colormap, 0, 0, 1);
                    unsafe { cw(dpy, root, pos.0, pos.1, w, h, 0, 32, 1, visual, 0x201A, &mut swa) }
                } else { unsafe { create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0) } }
            } else { unsafe { create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0) } };
            if win == 0 {
                if colormap != 0 && let Some(fc) = free_cmap { unsafe { fc(dpy, colormap) }; }
                unsafe { close_dpy(dpy); dlclose(lib) };
                return Err(WindowError::WindowCreateFailed);
            }
            if colormap == 0 && let Some(ca) = change_attrs {
                let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
                swa.bit_gravity = 1; // NorthWestGravity prevents black resize flash
                unsafe { ca(dpy, win, 0x10, &mut swa) };
            }
            if xdnd[0] != 0 && let Some(cp) = change_prop {
                let ver: c_ulong = 5;
                unsafe { cp(dpy, win, xdnd[0], if atom_atom != 0 { atom_atom } else { 4 }, 32, 0, (&ver as *const c_ulong).cast(), 1) };
            }
            if parent == 0 && atom_wm_protocols != 0 && atom_wm_delete != 0 && let Some(cp) = change_prop {
                unsafe { cp(dpy, win, atom_wm_protocols, if atom_atom != 0 { atom_atom } else { 4 }, 32, 0, (&atom_wm_delete as *const c_ulong).cast(), 1) };
            }
            if parent == 0 && dock_options.is_some() {
                let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
                if let Some(cp) = change_prop {
                    let motif = intern(b"_MOTIF_WM_HINTS\0");
                    if motif != 0 { let hints: [c_ulong; 5] = [2, 0, 0, 0, 0]; unsafe { cp(dpy, win, motif, motif, 32, 0, hints.as_ptr().cast(), 5) }; }
                    let (wm_state, above) = (intern(b"_NET_WM_STATE\0"), intern(b"_NET_WM_STATE_ABOVE\0"));
                    if dock_reserved {
                        let (wtype, dock_ty) = (intern(b"_NET_WM_WINDOW_TYPE\0"), intern(b"_NET_WM_WINDOW_TYPE_DOCK\0"));
                        if wtype != 0 && dock_ty != 0 { unsafe { cp(dpy, win, wtype, atom_ty, 32, 0, (&dock_ty as *const c_ulong).cast(), 1) }; }
                        let sticky = intern(b"_NET_WM_STATE_STICKY\0");
                        if wm_state != 0 && sticky != 0 && above != 0 { let st: [c_ulong; 2] = [sticky, above]; unsafe { cp(dpy, win, wm_state, atom_ty, 32, 0, st.as_ptr().cast(), 2) }; }
                        if let Some((partial, strut)) = dock_struts {
                            let (p32, s32) = (partial.map(c_ulong::from), strut.map(c_ulong::from));
                            if atom_strut_partial != 0 { unsafe { cp(dpy, win, atom_strut_partial, 6, 32, 0, p32.as_ptr().cast(), 12) }; }
                            if atom_strut != 0 { unsafe { cp(dpy, win, atom_strut, 6, 32, 0, s32.as_ptr().cast(), 4) }; }
                        }
                    } else if wm_state != 0 && above != 0 {
                        unsafe { cp(dpy, win, wm_state, atom_ty, 32, 0, (&above as *const c_ulong).cast(), 1) };
                    }
                }
                if let Some(mrw) = move_resize_win { unsafe { mrw(dpy, win, pos.0, pos.1, w, h) }; }
            }
            let gc = unsafe { create_gc(dpy, win, 0, null_mut()) };
            if gc.is_null() {
                unsafe { destroy_win(dpy, win) };
                if colormap != 0 && let Some(fc) = free_cmap { unsafe { fc(dpy, colormap) }; }
                unsafe { close_dpy(dpy); dlclose(lib) };
                return Err(WindowError::WindowCreateFailed);
            }
            unsafe {
                select_input(dpy, win, 0x0062_807F);
                if parent != 0 { select_input(dpy, parent, 0x0002_0000); }
                if root_win != 0 && root_win != win && root_win != parent { select_input(dpy, root_win, 0x0040_0000); }
                map_win(dpy, win); flush(dpy);
            }
            Ok(Self {
                lib, dpy, screen, win, parent, root_win, gc, visual, depth, colormap, scale, refresh_hz, cur_w: w, cur_h: h,
                wake: Arc::new(WakeFd::new()), bgra: Vec::new(), clipboard: None,
                atom_clipboard, atom_utf8, atom_text_plain_utf8, atom_incr, atom_targets, atom_atom, atom_prop, atom_rm,
                atom_workarea, atom_net_wm_name, atom_wm_protocols, atom_wm_delete,
                atom_strut_partial, atom_strut, dock_options, dock_reserved, granted_backdrop: crate::Backdrop::Opaque, dock_monitor_rect, dock_root_size, pending_dock_resize: None,
                xdnd, xdnd_src: 0, xdnd_has_uri: false, file_drops: Vec::new(), cur_cursor: 0, last_cursor: None,
                last_input_time: 0, last_press: None, x11rb_conn: None, outbound_drag: None, disconnected: false, close_pending: false,
                keys: crate::keys::KeyGate::default(),
                pending, next_event, create_image, put_image, flush, resize_win, move_resize_win, map_win, unmap_win, free_gc, destroy_win, close_dpy, connection_number, get_attrs,
                lookup_string, set_input_focus, set_error_handler, sync, set_sel_owner, get_sel_owner, convert_sel, change_prop, delete_prop,
                get_win_prop, xfree, send_event, check_typed_win_event, keysym_to_keycode, rm_string, translate_coords,
                create_font_cursor, define_cursor, undefine_cursor, free_cursor, ungrab_pointer,
            })
        }
        fn intern(&self, name: &[u8]) -> c_ulong {
            let f = opt_sym!(self.lib, "XInternAtom", unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_ulong);
            f.map_or(0, |ia| unsafe { ia(self.dpy, name.as_ptr().cast(), 0) })
        }
        fn top_level_ancestor(&self) -> c_ulong {
            let mut cur = if self.parent != 0 { self.parent } else { self.win };
            let Some(qt) = opt_sym!(self.lib, "XQueryTree", unsafe extern "C" fn(Ptr, c_ulong, *mut c_ulong, *mut c_ulong, *mut *mut c_ulong, *mut c_uint) -> c_int) else { return cur; };
            for _ in 0..32 {
                let (mut r, mut p, mut ch, mut n) = (0, 0, null_mut(), 0);
                if unsafe { qt(self.dpy, cur, &mut r, &mut p, &mut ch, &mut n) } == 0 { break; }
                if !ch.is_null() && let Some(xf) = self.xfree { unsafe { xf(ch.cast()) }; }
                if p == 0 || p == r { break; }
                cur = p;
            }
            cur
        }
        pub(super) fn window_caps(&self) -> crate::WindowCaps {
            let cm_name = format!("_NET_WM_CM_S{}\0", self.screen);
            let cm_atom = self.intern(cm_name.as_bytes());
            let has_cm = cm_atom != 0 && self.get_sel_owner.is_some_and(|gso| unsafe { gso(self.dpy, cm_atom) } != 0);
            let has_argb = has_cm && opt_sym!(self.lib, "XMatchVisualInfo", unsafe extern "C" fn(Ptr, c_int, c_int, c_int, *mut XVisualInfo) -> c_int)
                .is_some_and(|mv| { let mut vi: XVisualInfo = unsafe { std::mem::zeroed() }; unsafe { mv(self.dpy, self.screen, 32, 4, &mut vi) != 0 } });
            let mut has_blur = false;
            if has_argb && let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree) {
                let (sup, blur) = (self.intern(b"_NET_SUPPORTED\0"), self.intern(b"_KDE_NET_WM_BLUR_BEHIND_REGION\0"));
                if sup != 0 && blur != 0 {
                    let (mut ty, mut fmt, mut n, mut after, mut prop) = (0, 0, 0, 0, null_mut());
                    if unsafe { gwp(self.dpy, self.root_win, sup, 0, 1024, 0, 4, &mut ty, &mut fmt, &mut n, &mut after, &mut prop) } == 0 && !prop.is_null() {
                        if fmt == 32 && n > 0 { has_blur = unsafe { std::slice::from_raw_parts(prop.cast::<c_ulong>(), n as usize) }.contains(&blur); }
                        unsafe { xf(prop.cast()) };
                    }
                }
            }
            let backdrop = x11_backdrop_cap(has_argb, has_blur);
            crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop }
        }
        pub(super) fn set_visible(&mut self, visible: bool) {
            if visible { unsafe { (self.map_win)(self.dpy, self.win); (self.flush)(self.dpy); } }
            else if let Some(um) = self.unmap_win { unsafe { um(self.dpy, self.win); (self.flush)(self.dpy); } }
        }
        pub(super) fn focus(&mut self, intent: &crate::UserIntent) -> bool {
            let active = self.intern(b"_NET_ACTIVE_WINDOW\0");
            let user_time = self.intern(b"_NET_WM_USER_TIME\0");
            if user_time != 0 && intent.time_ms() != 0 && let Some(cp) = self.change_prop {
                let t = c_ulong::from(intent.time_ms());
                unsafe { cp(self.dpy, self.win, user_time, 6, 32, 0, (&t as *const c_ulong).cast(), 1) };
            }
            if active != 0 && let Some(se) = self.send_event {
                let mut cm = XClientMessageEvent { ev_type: 33, serial: 0, send_event: 1, display: self.dpy, window: self.win, message_type: active, format: 32, data: [1, c_long::from(intent.time_ms()), 0, 0, 0] };
                unsafe { se(self.dpy, self.root_win, 0, 0x0018_0000, (&mut cm as *mut XClientMessageEvent).cast()); (self.flush)(self.dpy); }
                return true;
            }
            false
        }
        pub(super) fn open_top_level(&self, req: &crate::WindowRequest, intent: &crate::UserIntent) -> Result<(Self, crate::Backdrop), WindowError> {
            let caps = self.window_caps();
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let wa = self.work_area_for_scale(self.scale).unwrap_or((0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1));
            let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
            let mut ex = 0; let mut ey = 0; let mut ch = 0 as c_ulong;
            if let Some(tc) = self.translate_coords { unsafe { tc(self.dpy, self.win, self.root_win, 0, 0, &mut ex, &mut ey, &mut ch) }; }
            let s = self.scale.clamp(0.25, 8.0);
            let ed_rect = ((f64::from(ex) / s).round() as i32, (f64::from(ey) / s).round() as i32, (f64::from(self.cur_w) / s).round() as u32, (f64::from(self.cur_h) / s).round() as u32);
            let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), ed_rect, wa);
            let (px, py) = ((f64::from(lx) * s).round() as i32, (f64::from(ly) * s).round() as i32);
            let (pw, ph) = ((f64::from(lw) * s).round().max(1.0) as u32, (f64::from(lh) * s).round().max(1.0) as u32);
            let mut child = Self::open_inner(0, (px, py), pw, ph, granted >= crate::Backdrop::Translucent, None)?;
            child.set_scale(s);
            child.set_title(&req.title);
            let host_top = self.top_level_ancestor();
            if host_top != 0 && let Some(stf) = opt_sym!(child.lib, "XSetTransientForHint", unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int) {
                unsafe { stf(child.dpy, child.win, host_top) };
            }
            if let Some(cp) = child.change_prop {
                let (wtype, util) = (child.intern(b"_NET_WM_WINDOW_TYPE\0"), child.intern(b"_NET_WM_WINDOW_TYPE_UTILITY\0"));
                if wtype != 0 && util != 0 { unsafe { cp(child.dpy, child.win, wtype, 4, 32, 0, (&util as *const c_ulong).cast(), 1) }; }
                let _ = child.set_backdrop(granted);
            }
            if let Some(snh) = opt_sym!(child.lib, "XSetWMNormalHints", unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints)) {
                let (min_pw, min_ph) = ((f64::from(req.min_size.0.max(1)) * s).round() as c_int, (f64::from(req.min_size.1.max(1)) * s).round() as c_int);
                let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
                hints.flags = 1 << 4; (hints.min_w, hints.min_h) = (min_pw, min_ph);
                if !req.resizable { hints.flags |= 1 << 5; (hints.min_w, hints.min_h, hints.max_w, hints.max_h) = (pw as c_int, ph as c_int, pw as c_int, ph as c_int); }
                unsafe { snh(child.dpy, child.win, &mut hints) };
            }
            let granted = child.granted_backdrop();
            if req.focus { let _ = child.focus(intent); }
            unsafe { (child.flush)(child.dpy) };
            Ok((child, granted))
        }
        pub(super) fn initial_size(&self) -> (u32, u32) { (self.cur_w, self.cur_h) }
        pub(super) fn event_fd(&self) -> Option<c_int> { let fd = unsafe { (self.connection_number)(self.dpy) }; (fd >= 0).then_some(fd) }
        pub(super) fn last_input_stamp(&self) -> (u32, u32) { (0, self.last_input_time) }
        pub(super) fn set_title(&mut self, title: &str) {
            if let Some(cp) = self.change_prop {
                if self.atom_net_wm_name != 0 && self.atom_utf8 != 0 {
                    unsafe { cp(self.dpy, self.win, self.atom_net_wm_name, self.atom_utf8, 8, 0, title.as_ptr(), title.len() as c_int) };
                }
                unsafe { cp(self.dpy, self.win, 39, XA_STRING, 8, 0, title.as_ptr(), title.len() as c_int); (self.flush)(self.dpy); }
            }
        }
        pub(super) fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
            let s = if scale.is_finite() && scale > 0.0 { scale } else { self.scale.max(1.0) };
            let mut phys: Option<(i32, i32, u32, u32)> = None;
            if self.atom_workarea != 0 && self.root_win != 0 && let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree) {
                let (mut ty, mut fmt, mut n, mut after, mut prop) = (0, 0, 0, 0, null_mut());
                if unsafe { gwp(self.dpy, self.root_win, self.atom_workarea, 0, 4, 0, 6, &mut ty, &mut fmt, &mut n, &mut after, &mut prop) } == 0 && !prop.is_null() {
                    if fmt == 32 && n >= 4 {
                        let vals = unsafe { std::slice::from_raw_parts(prop.cast::<c_ulong>(), 4) };
                        let (x, y, w, h) = (vals[0] as i32, vals[1] as i32, vals[2] as u32, vals[3] as u32);
                        if w > 0 && h > 0 { phys = Some((x, y, w, h)); }
                    }
                    unsafe { xf(prop.cast()) };
                }
            }
            if phys.is_none() && self.root_win != 0 && let Some(ga) = self.get_attrs {
                let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
                if unsafe { ga(self.dpy, self.root_win, &mut attrs) } != 0 && attrs.width > 0 && attrs.height > 0 {
                    phys = Some((0, 0, attrs.width as u32, attrs.height as u32));
                }
            }
            phys.map(|(x, y, w, h)| ((f64::from(x) / s).round() as i32, (f64::from(y) / s).round() as i32, (f64::from(w) / s).floor().max(1.0) as u32, (f64::from(h) / s).floor().max(1.0) as u32))
        }
        pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
            if self.dpy.is_null() || self.win == 0 {
                None
            } else {
                #[allow(clippy::unnecessary_cast)]
                let window = self.win as u64;
                Some(RawSurfaceHandle::Xlib { display: self.dpy as usize, window })
            }
        }
        fn delete_clip_prop(&self) { if let Some(dp) = self.delete_prop { unsafe { dp(self.dpy, self.win, self.atom_prop); (self.flush)(self.dpy); } } }
        fn clipboard_atoms(&self) -> X11ClipboardAtoms {
            X11ClipboardAtoms { utf8_string: self.atom_utf8, string: XA_STRING, text_plain_utf8: self.atom_text_plain_utf8, incr: self.atom_incr }
        }
        pub(super) fn scale_factor(&self) -> f64 { self.scale }
        pub(super) fn set_scale(&mut self, scale: f64) { if scale.is_finite() && scale > 0.0 { self.scale = scale.clamp(0.25, 8.0); } }
        pub(super) fn refresh_hz(&self) -> f64 { self.refresh_hz }
        pub(super) fn wake_fd(&self) -> Arc<WakeFd> { Arc::clone(&self.wake) }
        fn read_root_scale(&self) -> Option<f64> {
            if let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree) && self.atom_rm != 0 && self.root_win != 0 {
                let (mut actual_type, mut actual_fmt, mut nitems, mut bytes_after) = (0, 0, 0, 0);
                let mut prop: *mut u8 = null_mut();
                if unsafe { gwp(self.dpy, self.root_win, self.atom_rm, 0, 65536, 0, 31, &mut actual_type, &mut actual_fmt, &mut nitems, &mut bytes_after, &mut prop) } == 0 && !prop.is_null() {
                    let s = if actual_fmt == 8 && nitems > 0 { std::ffi::CString::new(unsafe { std::slice::from_raw_parts(prop, nitems as usize) }).ok().map(|cs| parse_xft_dpi(cs.as_ptr())) } else { None };
                    unsafe { xf(prop.cast()) };
                    if s.is_some() { return s; }
                }
            }
            self.rm_string.map(|f| parse_xft_dpi(unsafe { f(self.dpy) }))
        }
        fn serve_selection_request(&self, req: &XSelectionRequestEvent) {
            let Some(se) = self.send_event else { return; };
            let prop = if req.property != 0 { req.property } else { req.target };
            let mut notify_prop = 0;
            if req.selection == self.atom_clipboard && self.atom_clipboard != 0 && let Some(cp) = self.change_prop {
                if req.target == self.atom_targets && self.atom_targets != 0 {
                    let mut targets = [self.atom_targets, self.atom_utf8, 31 as c_ulong];
                    let atom_ty = if self.atom_atom != 0 { self.atom_atom } else { 4 };
                    unsafe { cp(self.dpy, req.requestor, prop, atom_ty, 32, 0, targets.as_mut_ptr().cast(), targets.len() as c_int) };
                    notify_prop = prop;
                } else if (req.target == self.atom_utf8 || req.target == 31) && let Some(ref text) = self.clipboard {
                    unsafe { cp(self.dpy, req.requestor, prop, req.target, 8, 0, text.as_ptr(), text.len() as c_int) };
                    notify_prop = prop;
                }
            }
            let mut notify = XSelectionEvent { ev_type: 31, serial: 0, send_event: 1, display: self.dpy, requestor: req.requestor, selection: req.selection, target: req.target, property: notify_prop, time: req.time };
            unsafe { se(self.dpy, req.requestor, 0, 0, (&mut notify as *mut XSelectionEvent).cast()); (self.flush)(self.dpy); }
        }
        pub(super) fn clipboard_get(&self) -> Option<String> {
            if self.atom_clipboard == 0 { return self.clipboard.clone(); }
            if let Some(gso) = self.get_sel_owner {
                let owner = unsafe { gso(self.dpy, self.atom_clipboard) };
                if owner == self.win { return self.clipboard.clone(); }
                if owner == 0 { return None; }
            }
            let (Some(cs), Some(ctwe), Some(gwp), Some(xf)) = (self.convert_sel, self.check_typed_win_event, self.get_win_prop, self.xfree) else { return self.clipboard.clone(); };
            if self.atom_utf8 == 0 || self.atom_prop == 0 { return self.clipboard.clone(); }
            unsafe { cs(self.dpy, self.atom_clipboard, self.atom_utf8, self.atom_prop, self.win, 0); (self.flush)(self.dpy); }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
            let mut ev = XEventBuf([0; 48]);
            let fd = unsafe { (self.connection_number)(self.dpy) };
            let atoms = self.clipboard_atoms();
            loop {
                if std::time::Instant::now() >= deadline { return None; }
                if unsafe { ctwe(self.dpy, self.win, 31, (&mut ev as *mut XEventBuf).cast()) } != 0 {
                    let sel = unsafe { &*(&ev as *const XEventBuf).cast::<XSelectionEvent>() };
                    if sel.selection != self.atom_clipboard { continue; }
                    if sel.property == 0 { return None; }
                    let (mut actual_type, mut actual_fmt, mut nitems, mut bytes_after) = (0, 0, 0, 0);
                    let mut prop: *mut u8 = null_mut();
                    let rc = unsafe { gwp(self.dpy, self.win, self.atom_prop, 0, 262_144, 1, 0, &mut actual_type, &mut actual_fmt, &mut nitems, &mut bytes_after, &mut prop) };
                    if rc != 0 || prop.is_null() {
                        if !prop.is_null() { unsafe { xf(prop.cast()) }; }
                        return None;
                    }
                    let is_incr = atoms.incr != 0 && actual_type == atoms.incr;
                    if !is_incr {
                        if bytes_after > 0 { unsafe { xf(prop.cast()) }; self.delete_clip_prop(); return None; }
                        let bytes = unsafe { std::slice::from_raw_parts(prop, nitems as usize) };
                        let out = decode_x11_clipboard_bytes(actual_type, actual_fmt, bytes, atoms);
                        unsafe { xf(prop.cast()) };
                        return out;
                    }
                    unsafe { xf(prop.cast()); (self.flush)(self.dpy); }
                    let mut incr = IncrAssembler::new(atoms);
                    let incr_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                    loop {
                        if std::time::Instant::now() >= incr_deadline { return None; }
                        if unsafe { ctwe(self.dpy, self.win, 28, (&mut ev as *mut XEventBuf).cast()) } != 0 {
                            let pev = unsafe { &*(&ev as *const XEventBuf).cast::<XPropertyEvent>() };
                            if pev.atom == self.atom_prop && pev.state == 0 {
                                let (mut c_ty, mut c_fmt, mut c_n, mut c_after) = (0, 0, 0, 0);
                                let mut c_prop: *mut u8 = null_mut();
                                let crc = unsafe { gwp(self.dpy, self.win, self.atom_prop, 0, 262_144, 1, 0, &mut c_ty, &mut c_fmt, &mut c_n, &mut c_after, &mut c_prop) };
                                if crc != 0 || c_prop.is_null() {
                                    if !c_prop.is_null() { unsafe { xf(c_prop.cast()) }; }
                                    return None;
                                }
                                if c_after > 0 { unsafe { xf(c_prop.cast()) }; self.delete_clip_prop(); return None; }
                                let chunk = unsafe { std::slice::from_raw_parts(c_prop, c_n as usize) };
                                let step = incr.push_chunk(c_ty, c_fmt, chunk);
                                unsafe { xf(c_prop.cast()); (self.flush)(self.dpy); }
                                match step {
                                    Ok(true) => continue,
                                    Ok(false) => return incr.finish(),
                                    Err(()) => return None,
                                }
                            }
                            continue;
                        }
                        let rem = incr_deadline.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() || fd < 0 { return None; }
                        let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
                        let _ = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
                    }
                }
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() || fd < 0 { return None; }
                let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
                let _ = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
            }
        }
        pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
            self.clipboard = Some(text.to_owned());
            if self.atom_clipboard != 0 && let Some(sso) = self.set_sel_owner { unsafe { sso(self.dpy, self.atom_clipboard, self.win, 0); (self.flush)(self.dpy); } }
            true
        }
        pub(super) fn forward_key_to_parent(&mut self, key: NativeKey, mods: NativeMods, pressed: bool) {
            if self.parent == 0 { return; }
            let (Some(se), Some(k2c)) = (self.send_event, self.keysym_to_keycode) else { return; };
            let kc = unsafe { k2c(self.dpy, x11_key_to_keysym(key)) };
            if kc == 0 { return; }
            let state = (if mods.shift { 1 } else { 0 }) | (if mods.ctrl { 4 } else { 0 }) | (if mods.alt { 8 } else { 0 }) | (if mods.meta { 64 } else { 0 });
            let mut ev = XKeyEvent { ev_type: if pressed { 2 } else { 3 }, serial: 0, send_event: 1, display: self.dpy, window: self.parent, root: self.root_win, subwindow: 0, time: 0, x: 0, y: 0, x_root: 0, y_root: 0, state, keycode: c_uint::from(kc), same_screen: 1 };
            let _guard = X11_ERR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev = self.set_error_handler.map(|seh| unsafe { seh(Some(x11_ignore_error)) });
            unsafe { se(self.dpy, self.parent, 0, if pressed { 1 } else { 2 }, (&mut ev as *mut XKeyEvent).cast()); if let Some(xsync) = self.sync { xsync(self.dpy, 0); } else { (self.flush)(self.dpy); } }
            if let (Some(seh), Some(p)) = (self.set_error_handler, prev) { unsafe { seh(p) }; }
        }
        pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
            self.keys.set(claims, self.parent != 0 && self.parent != self.root_win);
        }
        /// Re-sends a key event the editor does not keep to the host's window, unchanged but for its target.
        fn forward_raw_key(&mut self, ev: &XEventBuf) {
            let Some(se) = self.send_event else { return; };
            if self.parent == 0 { return; }
            // SAFETY: `ev` holds a KeyPress or KeyRelease, whose layout is `XKeyEvent`.
            let mut key = unsafe { std::ptr::read((ev as *const XEventBuf).cast::<XKeyEvent>()) };
            (key.window, key.subwindow, key.send_event) = (self.parent, 0, 1);
            let mask = if key.ev_type == 2 { 1 } else { 2 };
            let _guard = X11_ERR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev = self.set_error_handler.map(|seh| unsafe { seh(Some(x11_ignore_error)) });
            unsafe { se(self.dpy, self.parent, 1, mask, (&mut key as *mut XKeyEvent).cast()); (self.flush)(self.dpy); }
            if let (Some(seh), Some(p)) = (self.set_error_handler, prev) { unsafe { seh(p) }; }
        }
        pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
            if let Some(f) = self.set_input_focus {
                let target = if focused { self.win } else if self.parent != 0 { self.parent } else { return; };
                let _guard = X11_ERR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let prev = self.set_error_handler.map(|seh| unsafe { seh(Some(x11_ignore_error)) });
                unsafe { f(self.dpy, target, 2, 0); if let Some(xsync) = self.sync { xsync(self.dpy, 0); } else { (self.flush)(self.dpy); } }
                if let (Some(seh), Some(p)) = (self.set_error_handler, prev) { unsafe { seh(p) }; }
            }
        }
        pub(super) fn start_outbound_drag(
            &mut self,
            ticket: matari_audio_drag_and_drop::StartTicket,
            origin: matari_audio_drag_and_drop::DragOrigin<'_>,
        ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
            use super::dnd_outbound::OutboundStartErr;
            let Some(press) = self.last_press else {
                return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other(
                    "X11 outbound drag requires an initiating pointer button press",
                ))));
            };
            if self.x11rb_conn.is_none() {
                match x11rb::rust_connection::RustConnection::connect(None) {
                    Ok((conn, _)) => self.x11rb_conn = Some(Box::new(conn)),
                    Err(err) => return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other(format!("x11rb connect failed: {err}"))))),
                }
            }
            let conn = self.x11rb_conn.as_deref().expect("connected");
            if let Some(old) = self.outbound_drag.take() { let _ = old.supersede(conn); }
            // Release Xlib's implicit button-press grab before x11rb grabs the pointer for XDND.
            if let Some(ungrab) = self.ungrab_pointer { unsafe { ungrab(self.dpy, c_ulong::from(press.time)) }; }
            if let Some(sync) = self.sync { unsafe { sync(self.dpy, 0) }; } else { unsafe { (self.flush)(self.dpy) }; }
            match ticket.start_x11(conn, origin, press) {
                Ok(session) => { self.outbound_drag = Some(session); Ok(()) }
                Err(err) => Err(OutboundStartErr::Failed(err.to_string())),
            }
        }
        fn pump_outbound_drag(&mut self, out: &mut Vec<NativeEvent>) {
            use x11rb::connection::Connection;
            let (Some(session), Some(conn)) = (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref()) else { return; };
            let mut finished = false;
            loop {
                match conn.poll_for_event() {
                    Ok(Some(ev)) => {
                        if let Some((x, y, state)) = super::dnd_outbound::x11_lmb_release_event(&ev) {
                            out.push(NativeEvent::PointerUp(1, x, y, x11_mods(state)));
                        }
                        match session.handle_event(conn, &ev) {
                            Ok(matari_audio_drag_and_drop::X11SessionStatus::Active) => {}
                            Ok(matari_audio_drag_and_drop::X11SessionStatus::Finished) | Err(_) => { finished = true; break; }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => { finished = true; break; }
                }
            }
            if !finished {
                match session.poll(conn) {
                    Ok(matari_audio_drag_and_drop::X11SessionStatus::Active) => {}
                    Ok(matari_audio_drag_and_drop::X11SessionStatus::Finished) | Err(_) => { finished = true; }
                }
            }
            if finished {
                self.outbound_drag = None;
                self.wake.wake();
            }
        }
        pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
            if self.close_pending || !self.file_drops.is_empty() || self.pending_dock_resize.is_some() { return true; }
            if self.disconnected { return false; }
            if unsafe { (self.pending)(self.dpy) } > 0 { return true; }
            unsafe { (self.flush)(self.dpy) };
            let dpy_fd = unsafe { (self.connection_number)(self.dpy) };
            if self.outbound_drag.is_some() && let Some(conn) = &self.x11rb_conn {
                let x11rb_fd = conn.stream().as_raw_fd();
                let cap_ms = timeout_ms.map_or(16, |ms| ms.min(16)) as c_int;
                let wfd = self.wake.raw();
                let mut pfds = [
                    PollFd { fd: dpy_fd, events: POLLIN, revents: 0 },
                    PollFd { fd: x11rb_fd, events: POLLIN, revents: 0 },
                    PollFd { fd: wfd, events: POLLIN, revents: 0 },
                ];
                let nfds = if wfd >= 0 { 3 } else { 2 };
                let rc = unsafe { poll(pfds.as_mut_ptr(), nfds, cap_ms) };
                if rc > 0 {
                    if dpy_fd >= 0 && (pfds[0].revents & (POLLHUP | POLLERR)) != 0 {
                        self.disconnected = true; self.close_pending = true; return true;
                    }
                    if wfd >= 0 && (pfds[2].revents & POLLIN) != 0 { self.wake.drain(); }
                    return true;
                }
                return rc == 0 && timeout_ms != Some(0);
            }
            let (dpy_ready, wake_ready, dpy_disc) = poll_two_fds(dpy_fd, &self.wake, timeout_ms);
            if dpy_disc { self.disconnected = true; self.close_pending = true; return true; }
            dpy_ready || wake_ready
        }
        fn send_xdnd_msg(&self, target: c_ulong, msg_type: c_ulong, data: [c_long; 5]) {
            if target == 0 || msg_type == 0 { return; }
            let Some(se) = self.send_event else { return; };
            let mut cm = XClientMessageEvent { ev_type: 33, serial: 0, send_event: 1, display: self.dpy, window: target, message_type: msg_type, format: 32, data };
            unsafe { se(self.dpy, target, 0, 0, (&mut cm as *mut XClientMessageEvent).cast()); (self.flush)(self.dpy); }
        }
        fn xdnd_has_file_offer(&self, message: &XClientMessageEvent, uri_atom: c_ulong) -> bool {
            if uri_atom == 0 { return false; }
            if message.data[1] & 1 == 0 { return message.data[2..].contains(&(uri_atom as c_long)); }
            let (Some(get), Some(free), Some(set_handler)) = (self.get_win_prop, self.xfree, self.set_error_handler) else { return false; };
            let (mut ty, mut fmt, mut count, mut rest, mut data) = (0, 0, 0, 0, null_mut());
            let type_list = self.intern(b"XdndTypeList\0");
            if type_list == 0 { return false; }
            let _guard = X11_ERR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let status = unsafe {
                let previous = set_handler(Some(x11_ignore_error));
                let status = get(self.dpy, message.data[0] as c_ulong, type_list, 0, 256, 0, 4, &mut ty, &mut fmt, &mut count, &mut rest, &mut data);
                set_handler(previous);
                status
            };
            let matched = status == 0 && ty == 4 && fmt == 32 && !data.is_null()
                && unsafe { std::slice::from_raw_parts(data.cast::<c_ulong>(), count as usize) }.contains(&uri_atom);
            if !data.is_null() { unsafe { free(data.cast()) }; }
            matched
        }
        fn fetch_xdnd_uris(&self, time: c_ulong) -> Vec<String> {
            let (Some(cs), Some(ctwe), Some(gwp), Some(xf)) = (self.convert_sel, self.check_typed_win_event, self.get_win_prop, self.xfree) else { return Vec::new(); };
            let (sel, uri_atom, prop_atom) = (self.xdnd[7], self.xdnd[9], self.atom_prop);
            if sel == 0 || uri_atom == 0 || prop_atom == 0 { return Vec::new(); }
            unsafe { cs(self.dpy, sel, uri_atom, prop_atom, self.win, time); (self.flush)(self.dpy); }
            let (deadline, fd, mut ev) = (std::time::Instant::now() + std::time::Duration::from_millis(120), unsafe { (self.connection_number)(self.dpy) }, XEventBuf([0; 48]));
            while std::time::Instant::now() < deadline {
                if unsafe { ctwe(self.dpy, self.win, 31, (&mut ev as *mut XEventBuf).cast()) } != 0 {
                    let s = unsafe { &*(&ev as *const XEventBuf).cast::<XSelectionEvent>() };
                    if s.selection != sel || s.property == 0 { return Vec::new(); }
                    let (mut ty, mut fmt, mut n, mut after, mut ptr) = (0, 0, 0, 0, null_mut());
                    let ok = unsafe { gwp(self.dpy, self.win, prop_atom, 0, 65536, 1, 0, &mut ty, &mut fmt, &mut n, &mut after, &mut ptr) } == 0 && !ptr.is_null();
                    let paths = if ok && ty == uri_atom && fmt == 8 && n > 0 && after == 0 { crate::dnd::parse_uri_list(unsafe { std::slice::from_raw_parts(ptr, n as usize) }) } else { Vec::new() };
                    if !ptr.is_null() { unsafe { xf(ptr.cast()) }; }
                    return paths;
                }
                if fd >= 0 { let mut pfd = PollFd { fd, events: POLLIN, revents: 0 }; let _ = unsafe { poll(&mut pfd, 1, 10) }; }
            }
            Vec::new()
        }
        fn handle_xdnd(&mut self, cm: &XClientMessageEvent) -> bool {
            let [_, enter, pos, leave, drop_ev, status, finished, _, copy, uri_atom] = self.xdnd;
            if cm.message_type == enter && enter != 0 {
                self.xdnd_src = cm.data[0] as c_ulong;
                self.xdnd_has_uri = self.xdnd_has_file_offer(cm, uri_atom);
                return true;
            }
            if cm.message_type == pos && pos != 0 {
                self.xdnd_src = cm.data[0] as c_ulong;
                let (rx, ry) = (c_int::from((cm.data[2] >> 16) as i16), c_int::from(cm.data[2] as i16));
                let (mut wx, mut wy, mut child) = (rx, ry, 0 as c_ulong);
                if let Some(tc) = self.translate_coords { unsafe { tc(self.dpy, self.root_win, self.win, rx, ry, &mut wx, &mut wy, &mut child) }; }
                let (acc, act) = if self.xdnd_has_uri { (1, copy as c_long) } else { (0, 0) };
                self.send_xdnd_msg(self.xdnd_src, status, [self.win as c_long, acc, 0, 0, act]);
                if self.xdnd_has_uri { self.file_drops.push(crate::dnd::InboundDropEvent::Hover { x: wx as f32, y: wy as f32 }); }
                return true;
            }
            if cm.message_type == leave && leave != 0 {
                (self.xdnd_src, self.xdnd_has_uri) = (0, false);
                self.file_drops.push(crate::dnd::InboundDropEvent::Leave);
                return true;
            }
            if cm.message_type == drop_ev && drop_ev != 0 {
                let src = if cm.data[0] != 0 { cm.data[0] as c_ulong } else { self.xdnd_src };
                let paths = if self.xdnd_has_uri { self.fetch_xdnd_uris(cm.data[2] as c_ulong) } else { Vec::new() };
                self.send_xdnd_msg(src, finished, [self.win as c_long, c_long::from(!paths.is_empty()), if paths.is_empty() { 0 } else { copy as c_long }, 0, 0]);
                (self.xdnd_src, self.xdnd_has_uri) = (0, false);
                if !paths.is_empty() { self.file_drops.push(crate::dnd::InboundDropEvent::Drop(crate::dnd::DropData::Files(paths))); }
                return true;
            }
            false
        }
        pub(super) fn poll_file_drops(&mut self, out: &mut Vec<crate::dnd::InboundDropEvent>) { out.append(&mut self.file_drops); }
        pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
            if self.close_pending { self.close_pending = false; out.push(NativeEvent::CloseRequested); return; }
            if self.disconnected { return; }
            let mut ev = XEventBuf([0; 48]);
            let mut pending_resize: Option<(u32, u32, bool)> = None;
            while unsafe { (self.pending)(self.dpy) } > 0 {
                unsafe { (self.next_event)(self.dpy, (&mut ev as *mut XEventBuf).cast()) };
                let (ev_win, ev_type) = (unsafe { (&*(&ev as *const XEventBuf).cast::<XAnyEvent>()).window }, ev.0[0]);
                if ev_type == 22 && self.parent != 0 && ev_win == self.parent {
                    pending_resize = Some((ev.0[14].max(1) as u32, ev.0[15].max(1) as u32, true));
                    continue;
                }
                if ev_type == 28 && ev_win == self.root_win && self.atom_rm != 0 {
                    let prop_ev = unsafe { &*(&ev as *const XEventBuf).cast::<XPropertyEvent>() };
                    if prop_ev.atom == self.atom_rm && let Some(new_scale) = self.read_root_scale() && (new_scale - self.scale).abs() > 1e-4 {
                        self.scale = new_scale;
                        out.push(NativeEvent::ScaleChanged(new_scale));
                    }
                    continue;
                }
                if ev_win != self.win { continue; }
                match ev_type {
                    2 | 3 => {
                        self.last_input_time = unsafe { (&*(&ev as *const XEventBuf).cast::<XKeyEvent>()).time } as u32;
                        let (mods, mut buf, mut ks) = (x11_mods(ev.0[20]), [0u8; 32], 0 as c_ulong);
                        let n = self.lookup_string.map_or(0, |f| unsafe { f((&mut ev as *mut XEventBuf).cast(), buf.as_mut_ptr().cast(), buf.len() as c_int, &mut ks, null_mut()) });
                        let text: String = std::str::from_utf8(&buf[..n.max(0) as usize]).unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                        let key = x11_keysym(ks, &text);
                        if !self.keys.admit(key, &text, mods, ev_type == 2) {
                            self.forward_raw_key(&ev);
                            out.push(NativeEvent::KeyPassed { key, mods, pressed: ev_type == 2, xkb: None });
                        } else if ev_type == 2 { out.push(NativeEvent::KeyDown { key, text, mods }); } else { out.push(NativeEvent::KeyUp { key, mods }); }
                    }
                    4 => {
                        let btn_ev = unsafe { &*(&ev as *const XEventBuf).cast::<super::dnd_outbound::XButtonEvent>() };
                        self.last_input_time = btn_ev.time as u32;
                        if let Some(press) = super::dnd_outbound::x11_pointer_event_from_button(btn_ev) {
                            self.last_press = Some(press);
                        }
                        if btn_ev.button == 1 && let (Some(session), Some(conn)) = (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref()) {
                            let syn = super::dnd_outbound::x11_synthetic_button_press(btn_ev);
                            if !matches!(session.handle_event(conn, &syn), Ok(matari_audio_drag_and_drop::X11SessionStatus::Active)) {
                                self.outbound_drag = None;
                                self.wake.wake();
                            }
                        }
                        let mods = x11_mods(btn_ev.state as i32);
                        match btn_ev.button {
                            4 => out.push(NativeEvent::Wheel(0.0, 1.0, mods)),
                            5 => out.push(NativeEvent::Wheel(0.0, -1.0, mods)),
                            6 => out.push(NativeEvent::Wheel(-1.0, 0.0, mods)),
                            7 => out.push(NativeEvent::Wheel(1.0, 0.0, mods)),
                            btn => out.push(NativeEvent::PointerDown(btn as u8, btn_ev.x as f32, btn_ev.y as f32, mods)),
                        }
                    }
                    5 => {
                        self.last_input_time = unsafe { (&*(&ev as *const XEventBuf).cast::<XKeyEvent>()).time } as u32;
                        match ev.0[21] { 4..=7 => {} btn => out.push(NativeEvent::PointerUp(btn as u8, ev.0[16] as f32, ev.0[17] as f32, x11_mods(ev.0[20]))) }
                    }
                    6 => out.push(NativeEvent::PointerMove(ev.0[16] as f32, ev.0[17] as f32, x11_mods(ev.0[20]))),
                    7 => out.push(NativeEvent::PointerEnter), 8 => out.push(NativeEvent::PointerLeave),
                    9 => out.push(NativeEvent::FocusChanged(true)), 10 => out.push(NativeEvent::FocusChanged(false)),
                    12 => out.push(NativeEvent::Expose),
                    22 => if !pending_resize.is_some_and(|(_, _, fp)| fp) {
                        pending_resize = Some((ev.0[14].max(1) as u32, ev.0[15].max(1) as u32, false));
                    },
                    30 => self.serve_selection_request(unsafe { &*(&ev as *const XEventBuf).cast::<XSelectionRequestEvent>() }),
                    33 => {
                        let cm = unsafe { &*(&ev as *const XEventBuf).cast::<XClientMessageEvent>() };
                        if !self.handle_xdnd(cm) && self.atom_wm_delete != 0 && cm.data[0] as c_ulong == self.atom_wm_delete && cm.message_type == self.atom_wm_protocols {
                            out.push(NativeEvent::CloseRequested);
                        }
                    }
                    _ => {}
                }
            }
            if let Some((w, h)) = self.pending_dock_resize.take() {
                out.push(NativeEvent::Resize(w, h));
            }
            if let Some((w, h, from_parent)) = pending_resize && (w, h) != (self.cur_w, self.cur_h) {
                (self.cur_w, self.cur_h) = (w, h);
                if from_parent { unsafe { (self.resize_win)(self.dpy, self.win, w, h); (self.flush)(self.dpy); } }
                out.push(NativeEvent::Resize(w, h));
            }
            self.pump_outbound_drag(out);
        }
        pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
            rgba_to_bgra(rgba, &mut self.bgra);
            let img = unsafe { (self.create_image)(self.dpy, self.visual, self.depth, 2, 0, self.bgra.as_mut_ptr().cast(), w, h, 32, 0) };
            if img.is_null() { return Err(WindowError::PresentFailed); }
            unsafe { (self.put_image)(self.dpy, self.win, self.gc, img, 0, 0, 0, 0, w, h); (self.flush)(self.dpy); (*img).data = null_mut(); if let Some(d) = (*img).f.destroy_image { d(img); } }
            Ok(())
        }
        pub(super) fn resize(&mut self, w: u32, h: u32) { let (w, h) = (w.max(1), h.max(1)); (self.cur_w, self.cur_h) = (w, h); unsafe { (self.resize_win)(self.dpy, self.win, w, h); (self.flush)(self.dpy); } }
        pub(super) fn is_dock_reserved(&self) -> bool { self.dock_reserved }
        pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> { self.dock_options.as_ref().map(|d| d.edge) }
        pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
            let opts = self.dock_options.as_mut()?;
            opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
            let (edge, thick) = (opts.edge, opts.thickness_px);
            let (px, py, pw, ph, struts) = if self.dock_reserved {
                match super::dock::x11_dock_geometry_and_strut(edge, thick, self.dock_monitor_rect, self.dock_root_size, true) {
                    Ok(((px, py, pw, ph), partial, strut)) => (px, py, pw, ph, Some((partial, strut))),
                    Err(_) => { let (px, py, pw, ph) = super::dock::x11_fallback_dock_rect(edge, thick, self.dock_monitor_rect); (px, py, pw, ph, None) }
                }
            } else {
                let (px, py, pw, ph) = super::dock::x11_fallback_dock_rect(edge, thick, self.dock_monitor_rect);
                (px, py, pw, ph, None)
            };
            if (pw, ph) != (self.cur_w, self.cur_h) {
                self.pending_dock_resize = Some((pw, ph));
                self.wake.wake();
            }
            (self.cur_w, self.cur_h) = (pw, ph);
            unsafe {
                if let Some(mrw) = self.move_resize_win { mrw(self.dpy, self.win, px, py, pw, ph); }
                else { (self.resize_win)(self.dpy, self.win, pw, ph); }
                if let (Some((partial, strut)), Some(cp)) = (struts, self.change_prop) {
                    let (p32, s32) = (partial.map(c_ulong::from), strut.map(c_ulong::from));
                    if self.atom_strut_partial != 0 { cp(self.dpy, self.win, self.atom_strut_partial, 6, 32, 0, p32.as_ptr().cast(), 12); }
                    if self.atom_strut != 0 { cp(self.dpy, self.win, self.atom_strut, 6, 32, 0, s32.as_ptr().cast(), 4); }
                }
                (self.flush)(self.dpy);
                if let Some(s) = self.sync { s(self.dpy, 0); }
            }
            Some((pw, ph))
        }
        pub(super) fn set_cursor(&mut self, c: NativeCursor) {
            if self.last_cursor == Some(c) { return; }
            self.last_cursor = Some(c);
            if self.cur_cursor != 0 && let Some(fc) = self.free_cursor { unsafe { fc(self.dpy, self.cur_cursor) }; self.cur_cursor = 0; }
            let shape = match c {
                NativeCursor::Default => { if let Some(uc) = self.undefine_cursor { unsafe { uc(self.dpy, self.win); (self.flush)(self.dpy); } } return; }
                NativeCursor::Pointer => 60, NativeCursor::Text => 152, NativeCursor::Grab | NativeCursor::Grabbing | NativeCursor::Move => 52,
                NativeCursor::EwResize => 108, NativeCursor::NsResize => 116, NativeCursor::NwseResize => 136, NativeCursor::NeswResize => 134,
                NativeCursor::Crosshair => 34, NativeCursor::NotAllowed => 0,
            };
            if let (Some(cfc), Some(dc)) = (self.create_font_cursor, self.define_cursor) {
                let cid = unsafe { cfc(self.dpy, shape) };
                if cid != 0 { self.cur_cursor = cid; unsafe { dc(self.dpy, self.win, cid); (self.flush)(self.dpy); } }
            }
        }
        pub(super) fn destroy(&mut self) {
            if let (Some(session), Some(conn)) = (self.outbound_drag.take(), self.x11rb_conn.as_deref()) {
                let _ = session.cancel(conn);
            }
            self.x11rb_conn = None;
            self.last_cursor = None;
            if self.cur_cursor != 0 && let Some(fc) = self.free_cursor { unsafe { fc(self.dpy, self.cur_cursor) }; self.cur_cursor = 0; }
            if self.dock_reserved && let Some(dp) = self.delete_prop {
                if self.atom_strut_partial != 0 { unsafe { dp(self.dpy, self.win, self.atom_strut_partial) }; }
                if self.atom_strut != 0 { unsafe { dp(self.dpy, self.win, self.atom_strut) }; }
            }
            if self.colormap != 0 && let Some(fc) = opt_sym!(self.lib, "XFreeColormap", unsafe extern "C" fn(Ptr, c_ulong) -> c_int) { unsafe { fc(self.dpy, self.colormap) }; self.colormap = 0; }
            unsafe { (self.free_gc)(self.dpy, self.gc); (self.destroy_win)(self.dpy, self.win); (self.close_dpy)(self.dpy); dlclose(self.lib); }
        }
    }

    pub(super) const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
    pub(super) const WL_SHM_FORMAT_ARGB8888: u32 = 0;
    pub(super) type WlMarshalFlagsFn = unsafe extern "C" fn(Ptr, u32, *const c_void, u32, u32, ...) -> Ptr;

    #[repr(C)] struct WlRegistryListener { global: unsafe extern "C" fn(Ptr, Ptr, u32, *const c_char, u32), global_remove: unsafe extern "C" fn(Ptr, Ptr, u32) }
    #[repr(C)] struct WlBufferListener { release: unsafe extern "C" fn(Ptr, Ptr) }
    #[repr(C)] struct WlSeatListener { capabilities: unsafe extern "C" fn(Ptr, Ptr, u32), name: unsafe extern "C" fn(Ptr, Ptr, *const c_char) }
    #[repr(C)] struct WlPointerListener { enter: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, i32, i32), leave: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr), motion: unsafe extern "C" fn(Ptr, Ptr, u32, i32, i32), button: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32), axis: unsafe extern "C" fn(Ptr, Ptr, u32, u32, i32), frame: unsafe extern "C" fn(Ptr, Ptr), axis_source: unsafe extern "C" fn(Ptr, Ptr, u32), axis_stop: unsafe extern "C" fn(Ptr, Ptr, u32, u32), axis_discrete: unsafe extern "C" fn(Ptr, Ptr, u32, i32) }
    #[repr(C)] struct WlKeyboardListener { keymap: unsafe extern "C" fn(Ptr, Ptr, u32, c_int, u32), enter: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, Ptr), leave: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr), key: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32), modifiers: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32, u32), repeat_info: unsafe extern "C" fn(Ptr, Ptr, i32, i32) }

    fn evdev_key(code: u32, shift: bool) -> (NativeKey, String) {
        let ch = |lo: char, hi: char| { let c = if shift { hi } else { lo }; (NativeKey::Char(c), c.to_string()) };
        match code {
            1 => (NativeKey::Escape, String::new()), 14 => (NativeKey::Backspace, String::new()),
            15 => (NativeKey::Tab, String::new()), 28 | 96 => (NativeKey::Enter, String::new()),
            57 => (NativeKey::Space, " ".into()), 102 => (NativeKey::Home, String::new()),
            103 => (NativeKey::Up, String::new()), 104 => (NativeKey::PageUp, String::new()),
            105 => (NativeKey::Left, String::new()), 106 => (NativeKey::Right, String::new()),
            107 => (NativeKey::End, String::new()), 108 => (NativeKey::Down, String::new()),
            109 => (NativeKey::PageDown, String::new()), 111 => (NativeKey::Delete, String::new()),
            2..=11 => { let lo = b"1234567890"[(code - 2) as usize] as char; let hi = b"!@#$%^&*()"[(code - 2) as usize] as char; ch(lo, hi) }
            12 => ch('-', '_'), 13 => ch('=', '+'), 26 => ch('[', '{'), 27 => ch(']', '}'),
            39 => ch(';', ':'), 40 => ch('\'', '"'), 41 => ch('`', '~'), 43 => ch('\\', '|'),
            51 => ch(',', '<'), 52 => ch('.', '>'), 53 => ch('/', '?'),
            16..=25 => { let c = b"qwertyuiop"[(code - 16) as usize] as char; ch(c, c.to_ascii_uppercase()) }
            30..=38 => { let c = b"asdfghjkl"[(code - 30) as usize] as char; ch(c, c.to_ascii_uppercase()) }
            44..=50 => { let c = b"zxcvbnm"[(code - 44) as usize] as char; ch(c, c.to_ascii_uppercase()) }
            _ => (NativeKey::Unknown(code), String::new()),
        }
    }

    use super::wayland_input::{self, FileDrops, PointerCursor, Keyboard};
    use std::os::fd::{AsRawFd, BorrowedFd};
    use rustix::event::epoll;
    use wayland_client::protocol::wl_data_device::WlDataDevice;
    use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
    use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
    use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1::WpFractionalScaleV1};
    use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
    use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1};
    use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1};

    pub(super) struct WlInputState {
        cursor: PointerCursor,
        keymap: Option<Keyboard>,
        axis: [f32; 2], steps: [Option<i32>; 2],
        cursor_manager: Ptr,
        pub(super) drops: FileDrops,
        proxy_destroy: unsafe extern "C" fn(Ptr),
        pub(super) surface: Ptr,
        pub(super) marshal_flags: WlMarshalFlagsFn,
        pub(super) proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
        pointer_iface: *const c_void,
        keyboard_iface: *const c_void,
        pointer: Ptr,
        keyboard: Ptr,
        seat_ver: u32,
        ptr_on_self: bool,
        kb_on_self: bool,
        px: f32,
        py: f32,
        pub(super) scale: f32,
        pub(super) pending_preferred_scale: Option<f64>,
        mods: NativeMods,
        last_serial: u32,
        pub(super) last_press_serial: u32,
        last_time: u32,
        pub(super) outbound_sources: Vec<*mut super::dnd_outbound::WlOutboundSource>,
        events: Vec<NativeEvent>,
        pub(super) keys: crate::keys::KeyGate,
        raw_mods: u32,
    }

    impl WlInputState {
        #[cfg(test)]
        pub(super) fn new_for_test(
            proxy_destroy: unsafe extern "C" fn(Ptr),
            marshal_flags: WlMarshalFlagsFn,
            proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
        ) -> Self {
            Self {
                cursor: PointerCursor::default(), keymap: None, axis: [0.0; 2], steps: [None; 2],
                cursor_manager: null_mut(), drops: FileDrops::default(), proxy_destroy, surface: null_mut(),
                marshal_flags, proxy_add_listener, pointer_iface: null(), keyboard_iface: null(),
                pointer: null_mut(), keyboard: null_mut(), seat_ver: 5, ptr_on_self: true, kb_on_self: false,
                px: 0.0, py: 0.0, scale: 1.0, pending_preferred_scale: None, mods: NativeMods::default(),
                last_serial: 0, last_press_serial: 0, last_time: 0, outbound_sources: Vec::new(), events: Vec::new(),
                    keys: crate::keys::KeyGate::default(), raw_mods: 0,
            }
        }
        pub(super) fn record_pointer_button(&mut self, serial: u32, time: u32, state: u32) {
            (self.last_serial, self.last_time) = (serial, time);
            if state == 1 {
                self.last_press_serial = serial;
                for &src in &self.outbound_sources {
                    if !src.is_null() { unsafe { (*src).retire() }; }
                }
            }
        }
    }

    unsafe extern "C" fn wl_ptr_enter(d: Ptr, pointer: Ptr, serial: u32, surf: Ptr, sx: i32, sy: i32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        st.ptr_on_self = surf == st.surface;
        if st.ptr_on_self {
            st.cursor.serial = serial;
            st.cursor.apply(st.marshal_flags, pointer, st.seat_ver);
            (st.px, st.py) = (sx as f32 / 256.0, sy as f32 / 256.0);
            st.events.extend([NativeEvent::PointerEnter, NativeEvent::PointerMove(st.px * st.scale, st.py * st.scale, st.mods)]);
        }
    }
    unsafe extern "C" fn wl_ptr_leave(d: Ptr, _: Ptr, _: u32, surf: Ptr) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if surf == st.surface && st.ptr_on_self { st.ptr_on_self = false; st.events.push(NativeEvent::PointerLeave); }
    }
    unsafe extern "C" fn wl_ptr_motion(d: Ptr, _: Ptr, _: u32, sx: i32, sy: i32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        st.px = sx as f32 / 256.0; st.py = sy as f32 / 256.0;
        if st.ptr_on_self { st.events.push(NativeEvent::PointerMove(st.px * st.scale, st.py * st.scale, st.mods)); }
    }
    unsafe extern "C" fn wl_ptr_button(d: Ptr, _: Ptr, serial: u32, time: u32, btn: u32, state: u32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if !st.ptr_on_self { return; }
        st.record_pointer_button(serial, time, state);
        let b = match btn { 0x110 => 1, 0x111 => 3, 0x112 => 2, other => (other & 0xFF) as u8 };
        let (x, y) = (st.px * st.scale, st.py * st.scale);
        if state == 1 { st.events.push(NativeEvent::PointerDown(b, x, y, st.mods)); }
        else { st.events.push(NativeEvent::PointerUp(b, x, y, st.mods)); }
    }
    unsafe extern "C" fn wl_ptr_axis(d: Ptr, _: Ptr, _: u32, axis: u32, val: i32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if st.ptr_on_self && axis < 2 {
            st.axis[axis as usize] += (val as f32 / 256.0) / 10.0;
            if st.seat_ver < 5 { unsafe { wl_ptr_frame(d, null_mut()) }; }
        }
    }
    unsafe extern "C" fn wl_ptr_frame(d: Ptr, _: Ptr) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        let [y, x] = std::mem::take(&mut st.axis);
        let [dy, dx] = std::mem::take(&mut st.steps);
        if st.ptr_on_self && (x != 0.0 || y != 0.0 || dy.is_some() || dx.is_some()) {
            st.events.push(NativeEvent::Wheel(dx.map_or(x, |n| n as f32), -dy.map_or(y, |n| n as f32), st.mods));
        }
    }
    unsafe extern "C" fn wl_ptr_axis_src(_: Ptr, _: Ptr, _: u32) {}
    unsafe extern "C" fn wl_ptr_axis_stop(_: Ptr, _: Ptr, _: u32, _: u32) {}
    unsafe extern "C" fn wl_ptr_axis_disc(d: Ptr, _: Ptr, axis: u32, steps: i32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if let Some(delta) = st.steps.get_mut(axis as usize) { *delta = Some(delta.unwrap_or(0).saturating_add(steps)); }
    }
    static WL_POINTER_LISTENER: WlPointerListener = WlPointerListener {
        enter: wl_ptr_enter, leave: wl_ptr_leave, motion: wl_ptr_motion, button: wl_ptr_button,
        axis: wl_ptr_axis, frame: wl_ptr_frame, axis_source: wl_ptr_axis_src, axis_stop: wl_ptr_axis_stop, axis_discrete: wl_ptr_axis_disc,
    };

    unsafe extern "C" fn wl_kb_keymap(d: Ptr, _: Ptr, format: u32, fd: c_int, size: u32) {
        use std::os::fd::FromRawFd;
        if fd < 0 { return; }
        // SAFETY: the keymap event transfers ownership of the descriptor.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        st.keymap = if format == 1 { Keyboard::read(file, size) } else { None };
    }
    unsafe extern "C" fn wl_kb_enter(d: Ptr, _: Ptr, _: u32, surf: Ptr, _: Ptr) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        st.kb_on_self = surf == st.surface;
        if st.kb_on_self { st.events.push(NativeEvent::FocusChanged(true)); }
    }
    unsafe extern "C" fn wl_kb_leave(d: Ptr, _: Ptr, _: u32, surf: Ptr) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if surf == st.surface && st.kb_on_self { st.kb_on_self = false; st.events.push(NativeEvent::FocusChanged(false)); }
    }
    unsafe extern "C" fn wl_kb_key(d: Ptr, _: Ptr, serial: u32, time: u32, key: u32, state: u32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if !st.kb_on_self { return; }
        (st.last_serial, st.last_time) = (serial, time);
        let (k, text) = st.keymap.as_ref().map_or_else(|| evdev_key(key, st.mods.shift), |keymap| keymap.key(key));
        if !st.keys.admit(k, &text, st.mods, state == 1) {
            let sym = st.keymap.as_ref().map_or(0, |keymap| keymap.sym(key));
            st.events.push(NativeEvent::KeyPassed { key: k, mods: st.mods, pressed: state == 1, xkb: Some([key.saturating_add(8), sym, st.raw_mods]) });
            return;
        }
        if state == 1 { st.events.push(NativeEvent::KeyDown { key: k, text, mods: st.mods }); }
        else { st.events.push(NativeEvent::KeyUp { key: k, mods: st.mods }); }
    }
    unsafe extern "C" fn wl_kb_mods(d: Ptr, _: Ptr, _: u32, dep: u32, lat: u32, locked: u32, group: u32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        st.raw_mods = dep | lat | locked;
        st.mods = if let Some(keymap) = &mut st.keymap { keymap.update(dep, lat, locked, group) } else { x11_mods((dep | lat) as i32) };
    }
    unsafe extern "C" fn wl_kb_repeat(_: Ptr, _: Ptr, _: i32, _: i32) {}
    static WL_KEYBOARD_LISTENER: WlKeyboardListener = WlKeyboardListener {
        keymap: wl_kb_keymap, enter: wl_kb_enter, leave: wl_kb_leave, key: wl_kb_key, modifiers: wl_kb_mods, repeat_info: wl_kb_repeat,
    };

    unsafe extern "C" fn wl_seat_caps(d: Ptr, seat: Ptr, caps: u32) {
        if d.is_null() { return; }; let st = unsafe { &mut *d.cast::<WlInputState>() };
        if (caps & 1) != 0 && st.pointer.is_null() {
            let p = unsafe { (st.marshal_flags)(seat, 0, st.pointer_iface, st.seat_ver, 0, null::<c_void>()) };
            if !p.is_null() {
                st.pointer = p;
                st.cursor.attach(st.marshal_flags, st.cursor_manager, p);
                let lp = (&WL_POINTER_LISTENER as *const WlPointerListener).cast::<*const c_void>();
                unsafe { (st.proxy_add_listener)(p, lp, d) };
            }
        }
        if (caps & 1) == 0 && !st.pointer.is_null() {
            st.cursor.detach(st.marshal_flags);
            unsafe { if st.seat_ver >= 3 { (st.marshal_flags)(st.pointer, 1, null(), st.seat_ver, WL_MARSHAL_FLAG_DESTROY); } else { (st.proxy_destroy)(st.pointer); } }
            st.pointer = null_mut();
            if std::mem::take(&mut st.ptr_on_self) { st.events.push(NativeEvent::PointerLeave); }
        }
        if (caps & 2) != 0 && st.keyboard.is_null() {
            let k = unsafe { (st.marshal_flags)(seat, 1, st.keyboard_iface, st.seat_ver, 0, null::<c_void>()) };
            if !k.is_null() {
                st.keyboard = k;
                let lk = (&WL_KEYBOARD_LISTENER as *const WlKeyboardListener).cast::<*const c_void>();
                unsafe { (st.proxy_add_listener)(k, lk, d) };
            }
        }
        if (caps & 2) == 0 && !st.keyboard.is_null() {
            unsafe { if st.seat_ver >= 3 { (st.marshal_flags)(st.keyboard, 0, null(), st.seat_ver, WL_MARSHAL_FLAG_DESTROY); } else { (st.proxy_destroy)(st.keyboard); } }
            st.keyboard = null_mut();
            st.keymap = None;
            st.mods = NativeMods::default();
            if std::mem::take(&mut st.kb_on_self) { st.events.push(NativeEvent::FocusChanged(false)); }
        }
    }
    unsafe extern "C" fn wl_seat_name(_: Ptr, _: Ptr, _: *const c_char) {}
    static WL_SEAT_LISTENER: WlSeatListener = WlSeatListener { capabilities: wl_seat_caps, name: wl_seat_name };

    unsafe extern "C" fn wl_buffer_release(data: Ptr, _buffer: Ptr) {
        if !data.is_null() { unsafe { &*data.cast::<AtomicBool>() }.store(false, Ordering::Release); }
    }
    static WL_BUFFER_LISTENER: WlBufferListener = WlBufferListener { release: wl_buffer_release };

    #[repr(C)] struct WlMessage { name: *const c_char, signature: *const c_char, types: *const *const WlInterface }
    #[repr(C)] struct WlInterface { name: *const c_char, version: c_int, method_count: c_int, methods: *const WlMessage, event_count: c_int, events: *const WlMessage }
    unsafe impl Sync for WlMessage {}
    unsafe impl Sync for WlInterface {}

    pub(super) fn protocol_interface<P: wayland_client::Proxy>() -> *const c_void {
        P::interface().c_ptr.map_or(null(), |interface| std::ptr::from_ref(interface).cast())
    }

    macro_rules! custom_interface {
        ($name:ident, $wire_name:literal, [$($method:literal => $signature:literal),*], [$($event:literal => $event_signature:literal),*]) => {
            static $name: WlInterface = {
                let methods: &'static [WlMessage] = &[$(WlMessage { name: $method.as_ptr(), signature: $signature.as_ptr(), types: null() }),*];
                let events: &'static [WlMessage] = &[$(WlMessage { name: $event.as_ptr(), signature: $event_signature.as_ptr(), types: null() }),*];
                WlInterface { name: $wire_name.as_ptr(), version: 1, method_count: methods.len() as c_int, methods: methods.as_ptr(), event_count: events.len() as c_int, events: events.as_ptr() }
            };
        };
    }
    custom_interface!(CLAP_EMBED_IFACE, c"clap_surface_embedding_v1",
        [c"destroy" => c"", c"get_embedded_surface" => c"nos"], []);
    custom_interface!(CLAP_EMBEDDED_IFACE, c"clap_embedded_surface_v1",
        [c"destroy" => c"", c"get_parent_surface" => c"n", c"get_parent_toplevel" => c"n"],
        [c"position" => c"ii", c"closed" => c""]);
    custom_interface!(KDE_BLUR_MGR_IFACE, c"org_kde_kwin_blur_manager",
        [c"create" => c"no", c"unset" => c"o"], []);
    custom_interface!(KDE_BLUR_IFACE, c"org_kde_kwin_blur",
        [c"commit" => c"", c"set_region" => c"?o", c"release" => c""], []);

    #[repr(C)] struct XdgWmBaseListener { ping: unsafe extern "C" fn(Ptr, Ptr, u32) }
    #[repr(C)] struct XdgSurfaceListener { configure: unsafe extern "C" fn(Ptr, Ptr, u32) }
    #[repr(C)] struct XdgToplevelListener {
        configure: unsafe extern "C" fn(Ptr, Ptr, i32, i32, Ptr),
        close: unsafe extern "C" fn(Ptr, Ptr),
        configure_bounds: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
        wm_capabilities: unsafe extern "C" fn(Ptr, Ptr, Ptr),
    }
    #[repr(C)] struct ClapEmbeddedListener { position: unsafe extern "C" fn(Ptr, Ptr, i32, i32), closed: unsafe extern "C" fn(Ptr, Ptr) }
    #[repr(C)] struct ExtBgMgrListener { capabilities: unsafe extern "C" fn(Ptr, Ptr, u32) }
    #[repr(C)] struct WlOutputListener {
        geometry: unsafe extern "C" fn(Ptr, Ptr, i32, i32, i32, i32, i32, *const c_char, *const c_char, i32),
        mode: unsafe extern "C" fn(Ptr, Ptr, u32, i32, i32, i32),
        done: unsafe extern "C" fn(Ptr, Ptr),
        scale: unsafe extern "C" fn(Ptr, Ptr, i32),
        name: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
        description: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    }
    #[repr(C)] struct ZxdgOutputListener {
        logical_position: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
        logical_size: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
        done: unsafe extern "C" fn(Ptr, Ptr),
        name: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
        description: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    }
    #[repr(C)] struct ZwlrLayerSurfaceListener {
        configure: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32),
        closed: unsafe extern "C" fn(Ptr, Ptr),
    }
    #[repr(C)] struct XdgActTokenListener { done: unsafe extern "C" fn(Ptr, Ptr, *const c_char) }
    #[repr(C)] struct WpFracScaleListener { preferred_scale: unsafe extern "C" fn(Ptr, Ptr, u32) }
    pub(super) fn apply_preferred_scale(pending: &mut Option<f64>, input_scale: &mut f32, events: &mut Vec<NativeEvent>, scale_120: u32) -> Option<f64> {
        if scale_120 == 0 { return None; }
        let s = (f64::from(scale_120) / 120.0).clamp(0.25, 8.0);
        let prev = f64::from(*input_scale);
        *input_scale = s as f32;
        if (s - prev).abs() > 1e-4 { *pending = Some(s); events.push(NativeEvent::ScaleChanged(s)); }
        Some(s)
    }
    pub(super) fn x11_backdrop_cap(has_argb: bool, has_kde_blur: bool) -> crate::Backdrop {
        if has_argb && has_kde_blur {
            crate::Backdrop::Frosted
        } else if has_argb {
            crate::Backdrop::Translucent
        } else {
            crate::Backdrop::Opaque
        }
    }
    pub(super) fn wayland_surface_logical_extent(buf_w: u32, buf_h: u32, scale: f64) -> (i32, i32) {
        let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.25, 8.0) } else { 1.0 };
        let lw = (f64::from(buf_w.max(1)) / s).round().max(1.0).min(f64::from(i32::MAX / 4)) as i32;
        let lh = (f64::from(buf_h.max(1)) / s).round().max(1.0).min(f64::from(i32::MAX / 4)) as i32;
        (lw, lh)
    }
    pub(super) fn surface_scale_plan(buf_w: u32, buf_h: u32, scale: f64, has_viewport: bool, compositor_ver: u32) -> (Option<i32>, Option<(i32, i32)>) {
        let s = if scale.is_finite() && scale > 0.0 { scale.clamp(0.25, 8.0) } else { 1.0 };
        if has_viewport {
            ((compositor_ver >= 3).then_some(1), Some(wayland_surface_logical_extent(buf_w, buf_h, s)))
        } else { ((compositor_ver >= 3).then_some(s.round().max(1.0) as i32), None) }
    }
    pub(super) fn plan_backdrop_region(
        granted: crate::Backdrop,
        buf_w: u32,
        buf_h: u32,
        scale: f64,
        cached: Option<(i32, i32)>,
    ) -> Option<(i32, i32)> {
        if granted == crate::Backdrop::Translucent { return None; }
        let next = wayland_surface_logical_extent(buf_w, buf_h, scale);
        (cached != Some(next)).then_some(next)
    }
    unsafe extern "C" fn wp_frac_preferred_scale(data: Ptr, _: Ptr, scale: u32) {
        if data.is_null() { return; }
        let st = unsafe { &mut *data.cast::<WlInputState>() };
        apply_preferred_scale(&mut st.pending_preferred_scale, &mut st.scale, &mut st.events, scale);
    }
    struct WlXdgState {
        marshal_flags: WlMarshalFlagsFn,
        surface: Ptr,
        compositor_ver: u32,
        input: *mut WlInputState,
        scale: f64,
        close_pending: bool,
        pending_resize: Option<(u32, u32)>,
        bounds_logical: Option<(u32, u32)>,
        output_phys: Option<(u32, u32)>,
        output_scale: i32,
        ext_bg_caps: u32,
        layer_configured: Option<(u32, u32)>,
    }
    unsafe extern "C" fn xdg_wm_base_ping(data: Ptr, wm_base: Ptr, serial: u32) {
        if data.is_null() { return; }
        let st = unsafe { &*data.cast::<WlXdgState>() };
        unsafe { (st.marshal_flags)(wm_base, 3, null(), 1, 0, serial) };
    }
    unsafe extern "C" fn xdg_surface_configure(data: Ptr, xdg_surf: Ptr, serial: u32) {
        if data.is_null() { return; }
        let st = unsafe { &*data.cast::<WlXdgState>() };
        unsafe {
            (st.marshal_flags)(xdg_surf, 4, null(), 1, 0, serial);
            (st.marshal_flags)(st.surface, 6, null(), st.compositor_ver, 0);
        }
    }
    unsafe extern "C" fn xdg_toplevel_configure(data: Ptr, _: Ptr, w: i32, h: i32, _: Ptr) {
        if data.is_null() || w <= 0 || h <= 0 { return; }
        let st = unsafe { &mut *data.cast::<WlXdgState>() };
        let s = if !st.input.is_null() { f64::from(unsafe { (*st.input).scale }) } else { st.scale };
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let (pw, ph) = ((f64::from(w) * s).round().max(1.0) as u32, (f64::from(h) * s).round().max(1.0) as u32);
        if !st.input.is_null() { unsafe { (*st.input).events.push(NativeEvent::Resize(pw, ph)) }; }
        else { st.pending_resize = Some((pw, ph)); }
    }
    unsafe extern "C" fn xdg_toplevel_close(data: Ptr, _: Ptr) {
        if data.is_null() { return; }
        let st = unsafe { &mut *data.cast::<WlXdgState>() };
        if !st.input.is_null() { unsafe { (*st.input).events.push(NativeEvent::CloseRequested) }; }
        else { st.close_pending = true; }
    }
    unsafe extern "C" fn xdg_toplevel_bounds(data: Ptr, _: Ptr, w: i32, h: i32) {
        if !data.is_null() && w > 0 && h > 0 { unsafe { &mut *data.cast::<WlXdgState>() }.bounds_logical = Some((w as u32, h as u32)); }
    }
    unsafe extern "C" fn xdg_toplevel_caps(_: Ptr, _: Ptr, _: Ptr) {}
    unsafe extern "C" fn clap_embedded_pos(_: Ptr, _: Ptr, _: i32, _: i32) {}
    unsafe extern "C" fn clap_embedded_closed(data: Ptr, _: Ptr) {
        if !data.is_null() { unsafe { &mut *data.cast::<WlXdgState>() }.close_pending = true; }
    }
    unsafe extern "C" fn ext_bg_caps(data: Ptr, _: Ptr, flags: u32) {
        if !data.is_null() { unsafe { &mut *data.cast::<WlXdgState>() }.ext_bg_caps = flags; }
    }
    struct WlOutputEntry { proxy: Ptr, ver: u32, xdg_output: Ptr, name: Option<String>, xdg_state: *mut WlXdgState }
    unsafe extern "C" fn wl_out_geom(_: Ptr, _: Ptr, _: i32, _: i32, _: i32, _: i32, _: i32, _: *const c_char, _: *const c_char, _: i32) {}
    unsafe extern "C" fn wl_out_mode(data: Ptr, _: Ptr, flags: u32, w: i32, h: i32, _: i32) {
        if !data.is_null() && (flags & 1) != 0 && w > 0 && h > 0 {
            let entry = unsafe { &*data.cast::<WlOutputEntry>() };
            if !entry.xdg_state.is_null() { unsafe { &mut *entry.xdg_state }.output_phys = Some((w as u32, h as u32)); }
        }
    }
    unsafe extern "C" fn wl_out_done(_: Ptr, _: Ptr) {}
    unsafe extern "C" fn wl_out_scale(data: Ptr, _: Ptr, factor: i32) {
        if !data.is_null() && factor > 0 {
            let entry = unsafe { &*data.cast::<WlOutputEntry>() };
            if !entry.xdg_state.is_null() { unsafe { &mut *entry.xdg_state }.output_scale = factor; }
        }
    }
    unsafe extern "C" fn wl_out_name(data: Ptr, _: Ptr, name: *const c_char) {
        if !data.is_null() && !name.is_null() && let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str() {
            unsafe { &mut *data.cast::<WlOutputEntry>() }.name = Some(s.to_owned());
        }
    }
    unsafe extern "C" fn wl_out_desc(_: Ptr, _: Ptr, _: *const c_char) {}
    unsafe extern "C" fn zxdg_out_pos(_: Ptr, _: Ptr, _: i32, _: i32) {}
    unsafe extern "C" fn zxdg_out_size(_: Ptr, _: Ptr, _: i32, _: i32) {}
    unsafe extern "C" fn zxdg_out_done(_: Ptr, _: Ptr) {}
    unsafe extern "C" fn zxdg_out_name(data: Ptr, _: Ptr, name: *const c_char) {
        if !data.is_null() && !name.is_null() && let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str() {
            let entry = unsafe { &mut *data.cast::<WlOutputEntry>() };
            if entry.name.is_none() { entry.name = Some(s.to_owned()); }
        }
    }
    unsafe extern "C" fn zxdg_out_desc(_: Ptr, _: Ptr, _: *const c_char) {}
    unsafe extern "C" fn zwlr_layer_surface_configure(data: Ptr, layer_surf: Ptr, serial: u32, w: u32, h: u32) {
        if data.is_null() { return; }
        let st = unsafe { &mut *data.cast::<WlXdgState>() };
        unsafe { (st.marshal_flags)(layer_surf, 6, null(), 1, 0, serial) };
        if w > 0 && h > 0 {
            st.layer_configured = Some((w, h));
            let s = if !st.input.is_null() { f64::from(unsafe { (*st.input).scale }) } else { st.scale };
            let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
            let (pw, ph) = ((f64::from(w) * s).round().max(1.0) as u32, (f64::from(h) * s).round().max(1.0) as u32);
            if !st.input.is_null() { unsafe { (*st.input).events.push(NativeEvent::Resize(pw, ph)) }; }
            else { st.pending_resize = Some((pw, ph)); }
        }
    }
    unsafe extern "C" fn zwlr_layer_surface_closed(data: Ptr, _: Ptr) {
        if data.is_null() { return; }
        let st = unsafe { &mut *data.cast::<WlXdgState>() };
        if !st.input.is_null() { unsafe { (*st.input).events.push(NativeEvent::CloseRequested) }; }
        else { st.close_pending = true; }
    }
    struct WlActDone { marshal_flags: WlMarshalFlagsFn, activation: Ptr, target_surface: Ptr }
    unsafe extern "C" fn xdg_act_token_done(data: Ptr, tok_obj: Ptr, token: *const c_char) {
        if data.is_null() { return; }
        let st = unsafe { Box::from_raw(data.cast::<WlActDone>()) };
        if !token.is_null() && !st.activation.is_null() && !st.target_surface.is_null() {
            unsafe { (st.marshal_flags)(st.activation, 2, null(), 1, 0, token, st.target_surface) };
        }
        unsafe { (st.marshal_flags)(tok_obj, 4, null(), 1, WL_MARSHAL_FLAG_DESTROY) };
    }
    static XDG_WM_BASE_LISTENER: XdgWmBaseListener = XdgWmBaseListener { ping: xdg_wm_base_ping };
    static XDG_SURFACE_LISTENER: XdgSurfaceListener = XdgSurfaceListener { configure: xdg_surface_configure };
    static XDG_TOPLEVEL_LISTENER: XdgToplevelListener = XdgToplevelListener {
        configure: xdg_toplevel_configure, close: xdg_toplevel_close,
        configure_bounds: xdg_toplevel_bounds, wm_capabilities: xdg_toplevel_caps,
    };
    static CLAP_EMBEDDED_LISTENER: ClapEmbeddedListener = ClapEmbeddedListener { position: clap_embedded_pos, closed: clap_embedded_closed };
    static EXT_BG_MGR_LISTENER: ExtBgMgrListener = ExtBgMgrListener { capabilities: ext_bg_caps };
    static WL_OUTPUT_LISTENER: WlOutputListener = WlOutputListener { geometry: wl_out_geom, mode: wl_out_mode, done: wl_out_done, scale: wl_out_scale, name: wl_out_name, description: wl_out_desc };
    static ZXDG_OUTPUT_LISTENER: ZxdgOutputListener = ZxdgOutputListener { logical_position: zxdg_out_pos, logical_size: zxdg_out_size, done: zxdg_out_done, name: zxdg_out_name, description: zxdg_out_desc };
    static ZWLR_LAYER_SURFACE_LISTENER: ZwlrLayerSurfaceListener = ZwlrLayerSurfaceListener { configure: zwlr_layer_surface_configure, closed: zwlr_layer_surface_closed };
    static XDG_ACT_TOKEN_LISTENER: XdgActTokenListener = XdgActTokenListener { done: xdg_act_token_done };
    static WP_FRAC_SCALE_LISTENER: WpFracScaleListener = WpFracScaleListener { preferred_scale: wp_frac_preferred_scale };

    struct WlRegState {
        marshal_flags: WlMarshalFlagsFn,
        proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
        proxy_set_queue: Option<unsafe extern "C" fn(Ptr, Ptr)>,
        queue: Ptr,
        xdg_state: *mut WlXdgState,
        want_subcompositor: bool, want_nested: bool,
        compositor_iface: *const c_void, shm_iface: *const c_void, subcompositor_iface: *const c_void, seat_iface: *const c_void, output_iface: *const c_void,
        compositor: Ptr, compositor_ver: u32, shm: Ptr, subcompositor: Ptr, seat: Ptr, seat_ver: u32, outputs: Vec<(Ptr, u32)>,
        cursor_manager: Ptr, data_manager: Ptr, data_version: u32, xdg_version: u32,
        xdg_wm_base: Ptr, clap_embed: Ptr, zxdg_importer: Ptr, xdg_activation: Ptr, ext_bg_mgr: Ptr, kde_blur_mgr: Ptr,
        viewporter: Ptr, frac_mgr: Ptr, layer_shell: Ptr, layer_shell_ver: u32, xdg_output_mgr: Ptr, xdg_output_mgr_ver: u32,
    }
    unsafe extern "C" fn wl_registry_global(data: Ptr, registry: Ptr, name: u32, interface: *const c_char, version: u32) {
        if data.is_null() || interface.is_null() { return; }
        let st = unsafe { &mut *data.cast::<WlRegState>() };
        let iface_bytes = unsafe { CStr::from_ptr(interface) }.to_bytes();
        let bind_custom = |iface: *const c_void, cname: &CStr, ver: u32| -> Ptr {
            unsafe { (st.marshal_flags)(registry, 0, iface, ver, 0, name, cname.as_ptr(), ver, null::<c_void>()) }
        };
        if iface_bytes == b"wl_compositor" && st.compositor.is_null() {
            let ver = version.clamp(1, 4);
            let iface_name = unsafe { *st.compositor_iface.cast::<*const c_char>() };
            st.compositor = unsafe { (st.marshal_flags)(registry, 0, st.compositor_iface, ver, 0, name, iface_name, ver, null::<c_void>()) };
            st.compositor_ver = ver;
        } else if iface_bytes == b"wl_shm" && st.shm.is_null() {
            let iface_name = unsafe { *st.shm_iface.cast::<*const c_char>() };
            st.shm = unsafe { (st.marshal_flags)(registry, 0, st.shm_iface, 1, 0, name, iface_name, 1u32, null::<c_void>()) };
        } else if st.want_subcompositor && iface_bytes == b"wl_subcompositor" && st.subcompositor.is_null() {
            let iface_name = unsafe { *st.subcompositor_iface.cast::<*const c_char>() };
            st.subcompositor = unsafe { (st.marshal_flags)(registry, 0, st.subcompositor_iface, 1, 0, name, iface_name, 1u32, null::<c_void>()) };
        } else if iface_bytes == b"wl_seat" && st.seat.is_null() {
            let ver = version.clamp(1, 5);
            let iface_name = unsafe { *st.seat_iface.cast::<*const c_char>() };
            st.seat = unsafe { (st.marshal_flags)(registry, 0, st.seat_iface, ver, 0, name, iface_name, ver, null::<c_void>()) };
            st.seat_ver = ver;
        } else if iface_bytes == b"wl_output" && !st.output_iface.is_null() {
            let ver = version.clamp(1, 4);
            let iface_name = unsafe { *st.output_iface.cast::<*const c_char>() };
            let out_p = unsafe { (st.marshal_flags)(registry, 0, st.output_iface, ver, 0, name, iface_name, ver, null::<c_void>()) };
            if !out_p.is_null() { st.outputs.push((out_p, ver)); }
        } else if iface_bytes == b"wp_cursor_shape_manager_v1" && st.cursor_manager.is_null() {
            st.cursor_manager = bind_custom(protocol_interface::<WpCursorShapeManagerV1>(), c"wp_cursor_shape_manager_v1", 1);
        } else if iface_bytes == b"wl_data_device_manager" && st.data_manager.is_null() {
            st.data_version = version.clamp(1, 3);
            st.data_manager = bind_custom(protocol_interface::<WlDataDeviceManager>(), c"wl_data_device_manager", st.data_version);
        } else if iface_bytes == b"xdg_wm_base" && st.xdg_wm_base.is_null() {
            st.xdg_version = version.clamp(1, 4);
            st.xdg_wm_base = bind_custom(protocol_interface::<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase>(), c"xdg_wm_base", st.xdg_version);
        } else if st.want_nested && iface_bytes == b"clap_surface_embedding_v1" && st.clap_embed.is_null() {
            st.clap_embed = bind_custom(std::ptr::from_ref(&CLAP_EMBED_IFACE).cast(), c"clap_surface_embedding_v1", 1);
        } else if iface_bytes == b"zxdg_importer_v2" && st.zxdg_importer.is_null() {
            st.zxdg_importer = bind_custom(protocol_interface::<wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2>(), c"zxdg_importer_v2", 1);
        } else if iface_bytes == b"xdg_activation_v1" && st.xdg_activation.is_null() {
            st.xdg_activation = bind_custom(protocol_interface::<wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1>(), c"xdg_activation_v1", 1);
        } else if iface_bytes == b"ext_background_effect_manager_v1" && st.ext_bg_mgr.is_null() {
            let mgr = bind_custom(protocol_interface::<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>(), c"ext_background_effect_manager_v1", 1);
            if !mgr.is_null() {
                if !st.queue.is_null() && let Some(psq) = st.proxy_set_queue { unsafe { psq(mgr, st.queue) }; }
                if !st.xdg_state.is_null() {
                    unsafe { (st.proxy_add_listener)(mgr, (&EXT_BG_MGR_LISTENER as *const ExtBgMgrListener).cast(), st.xdg_state.cast()) };
                }
            }
            st.ext_bg_mgr = mgr;
        } else if iface_bytes == b"org_kde_kwin_blur_manager" && st.kde_blur_mgr.is_null() {
            st.kde_blur_mgr = bind_custom(std::ptr::from_ref(&KDE_BLUR_MGR_IFACE).cast(), c"org_kde_kwin_blur_manager", 1);
        } else if iface_bytes == b"wp_viewporter" && st.viewporter.is_null() {
            st.viewporter = bind_custom(protocol_interface::<WpViewporter>(), c"wp_viewporter", 1);
        } else if iface_bytes == b"wp_fractional_scale_manager_v1" && st.frac_mgr.is_null() {
            st.frac_mgr = bind_custom(protocol_interface::<WpFractionalScaleManagerV1>(), c"wp_fractional_scale_manager_v1", 1);
        } else if iface_bytes == b"zwlr_layer_shell_v1" && st.layer_shell.is_null() {
            st.layer_shell_ver = version.clamp(1, 4);
            st.layer_shell = bind_custom(protocol_interface::<ZwlrLayerShellV1>(), c"zwlr_layer_shell_v1", st.layer_shell_ver);
        } else if iface_bytes == b"zxdg_output_manager_v1" && st.xdg_output_mgr.is_null() {
            st.xdg_output_mgr_ver = version.clamp(1, 3);
            st.xdg_output_mgr = bind_custom(protocol_interface::<ZxdgOutputManagerV1>(), c"zxdg_output_manager_v1", st.xdg_output_mgr_ver);
        }
    }
    unsafe extern "C" fn wl_registry_global_remove(_: Ptr, _: Ptr, _: u32) {}
    static WL_REGISTRY_LISTENER: WlRegistryListener = WlRegistryListener { global: wl_registry_global, global_remove: wl_registry_global_remove };

    pub(super) fn create_shm_fd(size: usize) -> Result<c_int, WindowError> {
        #[cfg(target_arch = "x86_64")] const SYS_MEMFD_CREATE: c_long = 319;
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))] const SYS_MEMFD_CREATE: c_long = 279;
        #[cfg(target_arch = "x86")] const SYS_MEMFD_CREATE: c_long = 356;
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64", target_arch = "x86")))] const SYS_MEMFD_CREATE: c_long = -1;
        let mut fd: c_int = if SYS_MEMFD_CREATE >= 0 { unsafe { syscall(SYS_MEMFD_CREATE, c"morf-wl-shm".as_ptr(), 1u32) as c_int } } else { -1 };
        if fd < 0 {
            static SHM_SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SHM_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = unsafe { getpid() };
            let path = format!("/dev/shm/morf_wl_{pid}_{seq}\0");
            fd = unsafe { open(path.as_ptr().cast(), 0x800C2, 0o600u32) };
            if fd >= 0 { unsafe { unlink(path.as_ptr().cast()) }; }
        }
        if fd < 0 { return Err(WindowError::WindowCreateFailed); }
        let len = c_long::try_from(size).map_err(|_| { unsafe { close(fd) }; WindowError::InvalidDimensions })?;
        if unsafe { ftruncate(fd, len) } != 0 { unsafe { close(fd) }; return Err(WindowError::WindowCreateFailed); }
        Ok(fd)
    }

    struct ShmSlot { pool: Ptr, buffer: Ptr, fd: c_int, ptr: Ptr, size: usize, w: u32, h: u32, busy: *mut AtomicBool }
    impl ShmSlot {
        fn empty() -> Self { Self { pool: null_mut(), buffer: null_mut(), fd: -1, ptr: null_mut(), size: 0, w: 0, h: 0, busy: Box::into_raw(Box::new(AtomicBool::new(false))) } }
        #[inline] fn is_busy(&self) -> bool { unsafe { (*self.busy).load(Ordering::Acquire) } }
        #[inline] fn set_busy(&self, v: bool) { unsafe { (*self.busy).store(v, Ordering::Release) } }
        fn destroy(&mut self, marshal_flags: WlMarshalFlagsFn) {
            unsafe {
                if !self.buffer.is_null() { marshal_flags(self.buffer, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.buffer = null_mut(); }
                if !self.pool.is_null() { marshal_flags(self.pool, 1, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.pool = null_mut(); }
                if !self.ptr.is_null() && self.size > 0 { munmap(self.ptr, self.size); self.ptr = null_mut(); self.size = 0; }
                if self.fd >= 0 { close(self.fd); self.fd = -1; }
                self.w = 0; self.h = 0; self.set_busy(false);
            }
        }
    }

    pub(super) struct WaylandWindow {
        lib: Ptr, dpy: Ptr, queue: Ptr, owns_display: bool, is_nested: bool, pub(super) compositor: Ptr, pub(super) compositor_ver: u32, pub(super) shm: Ptr, subcompositor: Ptr,
        seat: Ptr, outputs: Vec<*mut WlOutputEntry>, xdg_output_mgr: Ptr, cursor_manager: Ptr, pub(super) data_manager: Ptr, pub(super) surface: Ptr, subsurface: Ptr, xdg_wm_base: Ptr, xdg_surface: Ptr, xdg_toplevel: Ptr,
        layer_shell: Ptr, layer_shell_ver: u32, layer_surface: Ptr, dock_options: Option<crate::shell::DockOptions>, dock_reserved: bool, granted_backdrop: crate::Backdrop, backdrop_region: Option<(i32, i32)>,
        clap_embed: Ptr, clap_embedded: Ptr, zxdg_importer: Ptr, zxdg_imported: Ptr, xdg_activation: Ptr,
        ext_bg_mgr: Ptr, ext_bg_surf: Ptr, kde_blur_mgr: Ptr, kde_blur: Ptr,
        viewporter: Ptr, viewport: Ptr, frac_mgr: Ptr, frac_scale: Ptr,
        xdg_state: *mut WlXdgState, pub(super) input: *mut WlInputState, slots: [ShmSlot; 2], next_slot: usize,
        buf_w: u32, buf_h: u32, pub(super) scale: f64, pub(super) wake: Arc<WakeFd>, bgra: Vec<u8>, clipboard: Option<String>,
        last_transient: Option<String>, last_activation_token: Option<String>,
        disconnected: bool, close_pending: bool, wants_write: bool,
        disconnect: unsafe extern "C" fn(Ptr), dispatch_pending: unsafe extern "C" fn(Ptr) -> c_int,
        prepare_read: unsafe extern "C" fn(Ptr) -> c_int, read_events: unsafe extern "C" fn(Ptr) -> c_int,
        cancel_read: unsafe extern "C" fn(Ptr), flush: unsafe extern "C" fn(Ptr) -> c_int, get_fd: unsafe extern "C" fn(Ptr) -> c_int,
        pub(super) marshal_flags: WlMarshalFlagsFn, proxy_destroy: unsafe extern "C" fn(Ptr),
        pub(super) proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
        queue_destroy: Option<unsafe extern "C" fn(Ptr)>,
        proxy_set_queue: Option<unsafe extern "C" fn(Ptr, Ptr)>,
        dispatch_queue_pending: Option<unsafe extern "C" fn(Ptr, Ptr) -> c_int>,
        prepare_read_queue: Option<unsafe extern "C" fn(Ptr, Ptr) -> c_int>,
        pub(super) shm_pool_iface: *const c_void, pub(super) buffer_iface: *const c_void, region_iface: *const c_void,
    }
    impl std::fmt::Debug for WaylandWindow {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WaylandWindow").field("surface", &self.surface).field("subsurface", &self.subsurface).field("scale", &self.scale).finish()
        }
    }
    impl WaylandWindow {
        pub(super) fn open_with_options(parent_dpy: Option<usize>, parent_surf: usize, w: u32, h: u32, title: &str, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
            Self::open_inner(parent_dpy, parent_surf, None, w, h, title, options)
        }
        pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
            let hosted = self.is_nested || !self.subsurface.is_null() || !self.clap_embedded.is_null();
            if !self.input.is_null() { unsafe { (*self.input).keys.set(claims, hosted) }; }
        }
        pub(super) fn open_nested(socket: c_int, token: &str, w: u32, h: u32, title: &str) -> Result<Self, WindowError> {
            if socket < 0 { return Err(WindowError::WindowCreateFailed); }
            Self::open_inner(None, 0, Some((socket, token)), w, h, title, &super::WindowOpenOptions::default())
        }
        fn open_inner(parent_dpy: Option<usize>, parent_surf: usize, nested: Option<(c_int, &str)>, mut w: u32, mut h: u32, title: &str, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
            let close_nested = || { if let Some((fd, _)) = nested && fd >= 0 { unsafe { close(fd) }; } };
            if nested.is_none() && ((parent_dpy.is_none() && parent_surf != 0) || matches!(parent_dpy, Some(0))) { return Err(WindowError::WindowCreateFailed); }
            let lib = unsafe { dlopen(c"libwayland-client.so.0".as_ptr(), 1) };
            if lib.is_null() { close_nested(); return Err(WindowError::LibraryUnavailable("libwayland-client.so.0")); }
            let connect = sym!(lib, "wl_display_connect", unsafe extern "C" fn(*const c_char) -> Ptr);
            let connect_fd = opt_sym!(lib, "wl_display_connect_to_fd", unsafe extern "C" fn(c_int) -> Ptr);
            let disconnect = sym!(lib, "wl_display_disconnect", unsafe extern "C" fn(Ptr));
            let roundtrip = sym!(lib, "wl_display_roundtrip", unsafe extern "C" fn(Ptr) -> c_int);
            let dispatch_pending = sym!(lib, "wl_display_dispatch_pending", unsafe extern "C" fn(Ptr) -> c_int);
            let prepare_read = sym!(lib, "wl_display_prepare_read", unsafe extern "C" fn(Ptr) -> c_int);
            let read_events = sym!(lib, "wl_display_read_events", unsafe extern "C" fn(Ptr) -> c_int);
            let cancel_read = sym!(lib, "wl_display_cancel_read", unsafe extern "C" fn(Ptr));
            let flush = sym!(lib, "wl_display_flush", unsafe extern "C" fn(Ptr) -> c_int);
            let get_fd = sym!(lib, "wl_display_get_fd", unsafe extern "C" fn(Ptr) -> c_int);
            let marshal_flags = sym!(lib, "wl_proxy_marshal_flags", WlMarshalFlagsFn);
            let proxy_destroy = sym!(lib, "wl_proxy_destroy", unsafe extern "C" fn(Ptr));
            let proxy_add_listener = sym!(lib, "wl_proxy_add_listener", unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int);
            let create_queue = opt_sym!(lib, "wl_display_create_queue", unsafe extern "C" fn(Ptr) -> Ptr);
            let queue_destroy = opt_sym!(lib, "wl_event_queue_destroy", unsafe extern "C" fn(Ptr));
            let proxy_set_queue = opt_sym!(lib, "wl_proxy_set_queue", unsafe extern "C" fn(Ptr, Ptr));
            let proxy_create_wrapper = opt_sym!(lib, "wl_proxy_create_wrapper", unsafe extern "C" fn(Ptr) -> Ptr);
            let proxy_wrapper_destroy = opt_sym!(lib, "wl_proxy_wrapper_destroy", unsafe extern "C" fn(Ptr));
            let roundtrip_queue = opt_sym!(lib, "wl_display_roundtrip_queue", unsafe extern "C" fn(Ptr, Ptr) -> c_int);
            let dispatch_queue_pending = opt_sym!(lib, "wl_display_dispatch_queue_pending", unsafe extern "C" fn(Ptr, Ptr) -> c_int);
            let prepare_read_queue = opt_sym!(lib, "wl_display_prepare_read_queue", unsafe extern "C" fn(Ptr, Ptr) -> c_int);
            let registry_iface = iface_sym!(lib, "wl_registry_interface");
            let compositor_iface = iface_sym!(lib, "wl_compositor_interface");
            let shm_iface = iface_sym!(lib, "wl_shm_interface");
            let shm_pool_iface = iface_sym!(lib, "wl_shm_pool_interface");
            let buffer_iface = iface_sym!(lib, "wl_buffer_interface");
            let surface_iface = iface_sym!(lib, "wl_surface_interface");
            let subcompositor_iface = iface_sym!(lib, "wl_subcompositor_interface");
            let subsurface_iface = iface_sym!(lib, "wl_subsurface_interface");
            let seat_iface = iface_sym!(lib, "wl_seat_interface");
            let pointer_iface = iface_sym!(lib, "wl_pointer_interface");
            let keyboard_iface = iface_sym!(lib, "wl_keyboard_interface");
            let output_iface = unsafe { dlsym(lib, c"wl_output_interface".as_ptr()).cast_const() };
            let region_iface = unsafe { dlsym(lib, c"wl_region_interface".as_ptr()).cast_const() };

            let (dpy, owns_display) = if let Some((fd, _)) = nested {
                let Some(cf) = connect_fd else { close_nested(); unsafe { dlclose(lib) }; return Err(WindowError::LibraryUnavailable("wl_display_connect_to_fd")); };
                let d = unsafe { cf(fd) };
                if d.is_null() { unsafe { close(fd); dlclose(lib) }; return Err(WindowError::DisplayOpenFailed); }
                (d, true)
            } else {
                match parent_dpy {
                    Some(raw) => (raw as Ptr, false),
                    None => {
                        let d = unsafe { connect(null()) };
                        if d.is_null() { unsafe { dlclose(lib) }; return Err(WindowError::DisplayOpenFailed); }
                        (d, true)
                    }
                }
            };
            let queue = if !owns_display { create_queue.map_or(null_mut(), |cq| unsafe { cq(dpy) }) } else { null_mut() };
            let mut win = Self {
                lib, dpy, queue, owns_display, is_nested: nested.is_some(), compositor: null_mut(), compositor_ver: 1, shm: null_mut(),
                subcompositor: null_mut(), seat: null_mut(), outputs: Vec::new(), xdg_output_mgr: null_mut(), cursor_manager: null_mut(), data_manager: null_mut(), surface: null_mut(), subsurface: null_mut(),
                xdg_wm_base: null_mut(), xdg_surface: null_mut(), xdg_toplevel: null_mut(), layer_shell: null_mut(), layer_shell_ver: 0, layer_surface: null_mut(), dock_options: None, dock_reserved: false, granted_backdrop: crate::Backdrop::Opaque, backdrop_region: None,
                clap_embed: null_mut(), clap_embedded: null_mut(), zxdg_importer: null_mut(), zxdg_imported: null_mut(),
                xdg_activation: null_mut(), ext_bg_mgr: null_mut(), ext_bg_surf: null_mut(), kde_blur_mgr: null_mut(), kde_blur: null_mut(),
                viewporter: null_mut(), viewport: null_mut(), frac_mgr: null_mut(), frac_scale: null_mut(),
                xdg_state: Box::into_raw(Box::new(WlXdgState {
                    marshal_flags, surface: null_mut(), compositor_ver: 1,
                    input: null_mut(), scale: 1.0, close_pending: false, pending_resize: None,
                    bounds_logical: None, output_phys: None, output_scale: 1, ext_bg_caps: 0, layer_configured: None,
                })), input: null_mut(), slots: [ShmSlot::empty(), ShmSlot::empty()], next_slot: 0,
                buf_w: w, buf_h: h, scale: 1.0, wake: Arc::new(WakeFd::new()), bgra: Vec::new(), clipboard: None,
                last_transient: None, last_activation_token: None, disconnected: false, close_pending: false, wants_write: false,
                disconnect, dispatch_pending, prepare_read, read_events, cancel_read, flush, get_fd,
                marshal_flags, proxy_destroy, proxy_add_listener, queue_destroy, proxy_set_queue,
                dispatch_queue_pending, prepare_read_queue, shm_pool_iface, buffer_iface, region_iface,
            };
            let dpy_target = if !queue.is_null() && let (Some(cw), Some(psq)) = (proxy_create_wrapper, proxy_set_queue) {
                let w_dpy = unsafe { cw(dpy) };
                if !w_dpy.is_null() { unsafe { psq(w_dpy, queue) }; w_dpy } else { dpy }
            } else { dpy };
            let registry = unsafe { marshal_flags(dpy_target, 1, registry_iface, 1, 0, null::<c_void>()) };
            if dpy_target != dpy && let Some(wd) = proxy_wrapper_destroy { unsafe { wd(dpy_target) }; }
            if registry.is_null() { return Err(WindowError::WindowCreateFailed); }
            if !queue.is_null() && let Some(psq) = proxy_set_queue { unsafe { psq(registry, queue) }; }
            let mut reg = WlRegState {
                marshal_flags, proxy_add_listener, proxy_set_queue, queue, xdg_state: win.xdg_state,
                want_subcompositor: parent_surf != 0, want_nested: nested.is_some(),
                compositor_iface, shm_iface, subcompositor_iface, seat_iface, output_iface,
                cursor_manager: null_mut(), data_manager: null_mut(), data_version: 0, xdg_version: 1,
                compositor: null_mut(), compositor_ver: 1, shm: null_mut(), subcompositor: null_mut(), seat: null_mut(), seat_ver: 1, outputs: Vec::new(),
                xdg_wm_base: null_mut(), clap_embed: null_mut(), zxdg_importer: null_mut(), xdg_activation: null_mut(), ext_bg_mgr: null_mut(), kde_blur_mgr: null_mut(),
                viewporter: null_mut(), frac_mgr: null_mut(), layer_shell: null_mut(), layer_shell_ver: 0, xdg_output_mgr: null_mut(), xdg_output_mgr_ver: 0,
            };
            let do_roundtrip = |d: Ptr, q: Ptr| -> c_int {
                if !q.is_null() && let Some(rtq) = roundtrip_queue { unsafe { rtq(d, q) } } else { unsafe { roundtrip(d) } }
            };
            unsafe {
                proxy_add_listener(registry, (&WL_REGISTRY_LISTENER as *const WlRegistryListener).cast(), (&mut reg as *mut WlRegState).cast());
                let rt = do_roundtrip(dpy, queue);
                proxy_destroy(registry);
                win.compositor = reg.compositor; win.compositor_ver = reg.compositor_ver; win.shm = reg.shm;
                win.subcompositor = reg.subcompositor; win.seat = reg.seat;
                win.cursor_manager = reg.cursor_manager; win.data_manager = reg.data_manager;
                win.xdg_wm_base = reg.xdg_wm_base; win.clap_embed = reg.clap_embed;
                win.zxdg_importer = reg.zxdg_importer; win.xdg_activation = reg.xdg_activation;
                win.ext_bg_mgr = reg.ext_bg_mgr; win.kde_blur_mgr = reg.kde_blur_mgr;
                win.viewporter = reg.viewporter; win.frac_mgr = reg.frac_mgr;
                win.layer_shell = reg.layer_shell; win.layer_shell_ver = reg.layer_shell_ver;
                win.xdg_output_mgr = reg.xdg_output_mgr;
                if rt < 0 || win.compositor.is_null() || win.shm.is_null() {
                    for (op, ov) in reg.outputs.drain(..) {
                        if ov >= 3 { marshal_flags(op, 0, null(), ov, WL_MARSHAL_FLAG_DESTROY); } else { proxy_destroy(op); }
                    }
                    return Err(WindowError::WindowCreateFailed);
                }
            }
            if !queue.is_null() && let Some(psq) = proxy_set_queue {
                for p in [win.compositor, win.shm, win.subcompositor, win.seat, win.cursor_manager, win.data_manager, win.xdg_wm_base, win.clap_embed, win.zxdg_importer, win.xdg_activation, win.ext_bg_mgr, win.kde_blur_mgr, win.viewporter, win.frac_mgr, win.layer_shell, win.xdg_output_mgr] {
                    if !p.is_null() { unsafe { psq(p, queue) }; }
                }
                for &(op, _) in &reg.outputs { unsafe { psq(op, queue) }; }
            }
            for (op, ov) in reg.outputs.drain(..) {
                win.outputs.push(Box::into_raw(Box::new(WlOutputEntry { proxy: op, ver: ov, xdg_output: null_mut(), name: None, xdg_state: null_mut() })));
            }
            win.surface = unsafe { marshal_flags(win.compositor, 0, surface_iface, win.compositor_ver, 0, null::<c_void>()) };
            if win.surface.is_null() { return Err(WindowError::WindowCreateFailed); }
            if !queue.is_null() && let Some(psq) = proxy_set_queue { unsafe { psq(win.surface, queue) }; }
            if parent_surf != 0 {
                if win.subcompositor.is_null() { return Err(WindowError::WindowCreateFailed); }
                win.subsurface = unsafe { marshal_flags(win.subcompositor, 1, subsurface_iface, 1, 0, null::<c_void>(), win.surface, parent_surf as Ptr) };
                if win.subsurface.is_null() { return Err(WindowError::WindowCreateFailed); }
                if !queue.is_null() && let Some(psq) = proxy_set_queue { unsafe { psq(win.subsurface, queue) }; }
                unsafe { marshal_flags(win.subsurface, 5, null(), 1, 0) };
            }
            if !win.seat.is_null() {
                let mut cursor = PointerCursor::default();
                cursor.init(marshal_flags, win.cursor_manager, win.compositor, surface_iface, win.compositor_ver, win.shm);
                let mut drops = FileDrops::default();
                if !win.data_manager.is_null() {
                    drops.version = reg.data_version;
                    // SAFETY: the display owns its socket for the duration of this registration.
                    let fd = unsafe { BorrowedFd::borrow_raw(get_fd(dpy)) };
                    drops.epoll = epoll::create(epoll::CreateFlags::CLOEXEC).ok().filter(|ep| {
                        epoll::add(ep, fd, epoll::EventData::new_u64(0), epoll::EventFlags::IN).is_ok()
                    });
                    if drops.epoll.is_some() {
                        drops.device = unsafe { marshal_flags(win.data_manager, 1, protocol_interface::<WlDataDevice>(), drops.version, 0, null::<c_void>(), win.seat) };
                        if !drops.device.is_null() && !queue.is_null() && let Some(psq) = proxy_set_queue { unsafe { psq(drops.device, queue) }; }
                    }
                }
                win.input = Box::into_raw(Box::new(WlInputState {
                    cursor, cursor_manager: win.cursor_manager, drops, proxy_destroy, keymap: None, axis: [0.0; 2], steps: [None; 2],
                    surface: win.surface, marshal_flags, proxy_add_listener, pointer_iface, keyboard_iface,
                    pointer: null_mut(), keyboard: null_mut(), seat_ver: reg.seat_ver,
                    ptr_on_self: false, kb_on_self: false, px: 0.0, py: 0.0, scale: win.scale as f32, pending_preferred_scale: None, mods: NativeMods::default(),
                    last_serial: 0, last_press_serial: 0, last_time: 0, outbound_sources: Vec::new(), events: Vec::new(),
                    keys: crate::keys::KeyGate::default(), raw_mods: 0,
                }));
                unsafe {
                    let device = (*win.input).drops.device;
                    if !device.is_null() { proxy_add_listener(device, wayland_input::data_device_listener(), win.input.cast()); }
                    proxy_add_listener(win.seat, (&WL_SEAT_LISTENER as *const WlSeatListener).cast(), win.input.cast());
                }
            }
            unsafe {
                (*win.xdg_state).surface = win.surface;
                (*win.xdg_state).compositor_ver = win.compositor_ver;
                (*win.xdg_state).input = win.input;
                (*win.xdg_state).scale = win.scale;
                for &entry in &win.outputs {
                    let op = (*entry).proxy;
                    let xdg_out = if !win.xdg_output_mgr.is_null() && reg.xdg_output_mgr_ver >= 2 {
                        let xo = marshal_flags(win.xdg_output_mgr, 1, protocol_interface::<ZxdgOutputV1>(), reg.xdg_output_mgr_ver, 0, null::<c_void>(), op);
                        if !xo.is_null() && !queue.is_null() && let Some(psq) = proxy_set_queue { psq(xo, queue); }
                        xo
                    } else { null_mut() };
                    (*entry).xdg_output = xdg_out;
                    (*entry).xdg_state = win.xdg_state;
                    proxy_add_listener(op, (&WL_OUTPUT_LISTENER as *const WlOutputListener).cast(), entry.cast());
                    if !xdg_out.is_null() { proxy_add_listener(xdg_out, (&ZXDG_OUTPUT_LISTENER as *const ZxdgOutputListener).cast(), entry.cast()); }
                }
                if !win.viewporter.is_null() {
                    win.viewport = marshal_flags(win.viewporter, 1, protocol_interface::<WpViewport>(), 1, 0, null::<c_void>(), win.surface);
                    if !win.viewport.is_null() && !queue.is_null() && let Some(psq) = proxy_set_queue { psq(win.viewport, queue); }
                }
                if !win.frac_mgr.is_null() {
                    win.frac_scale = marshal_flags(win.frac_mgr, 1, protocol_interface::<WpFractionalScaleV1>(), 1, 0, null::<c_void>(), win.surface);
                    if !win.frac_scale.is_null() {
                        if !queue.is_null() && let Some(psq) = proxy_set_queue { psq(win.frac_scale, queue); }
                        proxy_add_listener(win.frac_scale, (&WP_FRAC_SCALE_LISTENER as *const WpFracScaleListener).cast(), win.input.cast());
                    }
                }
            }
            if parent_surf == 0 && nested.is_none() && let Some(opts) = options.dock.as_ref() {
                let mut clamped = crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
                clamped.namespace = opts.namespace.clone();
                if !win.outputs.is_empty() && clamped.output.is_some() { let _ = do_roundtrip(dpy, queue); }
                if !win.layer_shell.is_null() {
                    let target_out = clamped.output.as_deref().and_then(|want| {
                        win.outputs.iter().find_map(|&ep| {
                            let e = unsafe { &*ep };
                            (e.name.as_deref() == Some(want)).then_some(e.proxy)
                        })
                    }).unwrap_or(null_mut());
                    let ns_str = super::dock::wayland_layer_namespace(title, clamped.namespace.as_deref());
                    let ns = std::ffi::CString::new(ns_str).unwrap_or_else(|_| c"morf-dock".to_owned());
                    unsafe {
                        let ls = marshal_flags(win.layer_shell, 0, protocol_interface::<ZwlrLayerSurfaceV1>(), win.layer_shell_ver, 0, null::<c_void>(), win.surface, target_out, 2u32, ns.as_ptr());
                        if !ls.is_null() {
                            win.layer_surface = ls;
                            win.assign_queue(ls);
                            proxy_add_listener(ls, (&ZWLR_LAYER_SURFACE_LISTENER as *const ZwlrLayerSurfaceListener).cast(), win.xdg_state.cast());
                            let (anchor, lw, lh, zone) = super::dock::wayland_layer_spec(clamped.edge, clamped.thickness_px);
                            marshal_flags(ls, 0, null(), win.layer_shell_ver, 0, lw, lh);
                            marshal_flags(ls, 1, null(), win.layer_shell_ver, 0, anchor);
                            marshal_flags(ls, 2, null(), win.layer_shell_ver, 0, zone);
                            let kb_mode: u32 = if win.layer_shell_ver >= 4 { 2 } else { 0 };
                            marshal_flags(ls, 4, null(), win.layer_shell_ver, 0, kb_mode);
                            marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                            let _ = do_roundtrip(dpy, queue);
                            win.dock_reserved = true;
                        }
                    }
                }
                win.dock_options = Some(clamped);
            }
            if let Some((_, tok)) = nested {
                if win.clap_embed.is_null() { return Err(WindowError::WindowCreateFailed); }
                let Ok(ctok) = std::ffi::CString::new(tok) else { return Err(WindowError::WindowCreateFailed); };
                unsafe {
                    let emb = marshal_flags(win.clap_embed, 1, (&CLAP_EMBEDDED_IFACE as *const WlInterface).cast(), 1, 0, null::<c_void>(), win.surface, ctok.as_ptr());
                    if emb.is_null() { return Err(WindowError::WindowCreateFailed); }
                    win.clap_embedded = emb;
                    proxy_add_listener(emb, (&CLAP_EMBEDDED_LISTENER as *const ClapEmbeddedListener).cast(), win.xdg_state.cast());
                    marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                    let _ = do_roundtrip(dpy, queue);
                    if (*win.xdg_state).close_pending { return Err(WindowError::WindowCreateFailed); }
                }
            } else if !win.dock_reserved && parent_surf == 0 && !win.xdg_wm_base.is_null() {
                unsafe {
                    proxy_add_listener(win.xdg_wm_base, (&XDG_WM_BASE_LISTENER as *const XdgWmBaseListener).cast(), win.xdg_state.cast());
                    let xdg_surf = marshal_flags(win.xdg_wm_base, 2, protocol_interface::<wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface>(), reg.xdg_version, 0, null::<c_void>(), win.surface);
                    if !xdg_surf.is_null() {
                        win.xdg_surface = xdg_surf;
                        proxy_add_listener(xdg_surf, (&XDG_SURFACE_LISTENER as *const XdgSurfaceListener).cast(), win.xdg_state.cast());
                        let toplevel = marshal_flags(xdg_surf, 1, protocol_interface::<wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel>(), reg.xdg_version, 0, null::<c_void>());
                        if !toplevel.is_null() {
                            win.xdg_toplevel = toplevel;
                            proxy_add_listener(toplevel, (&XDG_TOPLEVEL_LISTENER as *const XdgToplevelListener).cast(), win.xdg_state.cast());
                            if let Ok(ttl) = std::ffi::CString::new(title) { marshal_flags(toplevel, 2, null(), 1, 0, ttl.as_ptr()); }
                        }
                        marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                        let _ = do_roundtrip(dpy, queue);
                    }
                }
            } else if !win.dock_reserved && (!win.outputs.is_empty() || !win.ext_bg_mgr.is_null() || !win.input.is_null() || !win.frac_scale.is_null()) {
                let _ = do_roundtrip(dpy, queue);
            }
            let pref = (!win.input.is_null()).then(|| unsafe { (*win.input).pending_preferred_scale.take() }).flatten();
            if let Some(s) = pref {
                if !win.input.is_null() { unsafe { (*win.input).events.retain(|e| !matches!(e, NativeEvent::ScaleChanged(_))); } }
                win.set_scale(s);
            } else {
                let out_scale = unsafe { (*win.xdg_state).output_scale };
                if out_scale > 1 { win.set_scale(f64::from(out_scale)); } else { win.sync_surface_scale(); }
            }
            if let Some((cw, ch)) = unsafe { (*win.xdg_state).layer_configured } {
                let s = if win.scale.is_finite() && win.scale > 0.0 { win.scale } else { 1.0 };
                (w, h) = ((f64::from(cw) * s).round().max(1.0) as u32, (f64::from(ch) * s).round().max(1.0) as u32);
                (win.buf_w, win.buf_h) = (w, h);
                win.sync_surface_scale();
                unsafe {
                    (*win.xdg_state).pending_resize = None;
                    if !win.input.is_null() { (*win.input).events.retain(|e| !matches!(e, NativeEvent::Resize(..))); }
                }
            }
            win.alloc_slot(0, w, h)?;
            win.alloc_slot(1, w, h)?;
            if parent_surf == 0 && nested.is_none() { let _ = win.set_backdrop(options.backdrop); }
            win.flush_track();
            Ok(win)
        }
        pub(super) fn assign_queue(&self, proxy: Ptr) {
            if !proxy.is_null() && !self.queue.is_null() && let Some(psq) = self.proxy_set_queue {
                unsafe { psq(proxy, self.queue) };
            }
        }
        pub(super) fn sweep_outbound_sources(&mut self, force_all: bool) -> bool {
            if self.input.is_null() { return false; }
            let sources = &mut unsafe { &mut *self.input }.outbound_sources;
            super::dnd_outbound::sweep_outbound_sources(sources, self.marshal_flags, force_all)
        }
        pub(super) fn flush_track(&mut self) -> c_int {
            let rc = unsafe { (self.flush)(self.dpy) };
            let blocked = rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
            if self.wants_write != blocked && !self.input.is_null() && let Some(ep) = &unsafe { &*self.input }.drops.epoll {
                // SAFETY: the socket belongs to the live Wayland display.
                let fd = unsafe { BorrowedFd::borrow_raw((self.get_fd)(self.dpy)) };
                let mut flags = epoll::EventFlags::IN;
                if blocked { flags |= epoll::EventFlags::OUT; }
                let _ = epoll::modify(ep, fd, epoll::EventData::new_u64(0), flags);
            }
            self.wants_write = blocked;
            rc
        }
        pub(super) fn event_fd(&self) -> Option<c_int> {
            if !self.input.is_null() && let Some(ep) = &unsafe { &*self.input }.drops.epoll { return Some(ep.as_raw_fd()); }
            let fd = unsafe { (self.get_fd)(self.dpy) };
            (fd >= 0).then_some(fd)
        }
        pub(super) fn set_cursor(&mut self, requested: NativeCursor) {
            if self.input.is_null() || self.disconnected { return; }
            let st = unsafe { &mut *self.input };
            st.cursor.requested = requested;
            if st.ptr_on_self {
                st.cursor.apply(self.marshal_flags, st.pointer, st.seat_ver);
                self.flush_track();
            }
        }
        pub(super) fn poll_file_drops(&mut self, out: &mut Vec<crate::dnd::InboundDropEvent>) {
            if self.input.is_null() { return; }
            let drops = &mut unsafe { &mut *self.input }.drops;
            drops.drain(self.marshal_flags);
            out.append(&mut drops.events);
            self.flush_track();
        }
        pub(super) fn wants_write(&self) -> bool {
            // The aggregate fd exposes Wayland write readiness as readability.
            self.wants_write && (self.input.is_null() || unsafe { &*self.input }.drops.epoll.is_none())
        }
        pub(super) fn last_input_stamp(&self) -> (u32, u32) {
            if self.input.is_null() { (0, 0) } else { unsafe { ((*self.input).last_serial, (*self.input).last_time) } }
        }
        pub(super) fn set_sync(&mut self, sync: bool) {
            if !self.subsurface.is_null() {
                unsafe { (self.marshal_flags)(self.subsurface, if sync { 4 } else { 5 }, null(), 1, 0) };
                self.flush_track();
            }
        }
        pub(super) fn set_title(&mut self, title: &str) {
            if !self.xdg_toplevel.is_null() && let Ok(ttl) = std::ffi::CString::new(title) {
                unsafe { (self.marshal_flags)(self.xdg_toplevel, 2, null(), 1, 0, ttl.as_ptr()) };
                self.flush_track();
            }
        }
        pub(super) fn set_transient(&mut self, handle: &str) -> bool {
            self.last_transient = Some(handle.to_owned());
            if self.zxdg_importer.is_null() || self.xdg_toplevel.is_null() { return false; }
            let Ok(ch) = std::ffi::CString::new(handle) else { return false; };
            unsafe {
                if !self.zxdg_imported.is_null() { (self.marshal_flags)(self.zxdg_imported, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.zxdg_imported = null_mut(); }
                let imp = (self.marshal_flags)(self.zxdg_importer, 1, protocol_interface::<wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::ZxdgImportedV2>(), 1, 0, null::<c_void>(), ch.as_ptr());
                if imp.is_null() { return false; }
                self.zxdg_imported = imp;
                (self.marshal_flags)(imp, 1, null(), 1, 0, self.surface);
            }
            self.flush_track();
            true
        }
        pub(super) fn set_activation_token(&mut self, token: &str) -> bool {
            self.last_activation_token = Some(token.to_owned());
            if self.xdg_activation.is_null() || self.surface.is_null() { return false; }
            let Ok(ct) = std::ffi::CString::new(token) else { return false; };
            unsafe { (self.marshal_flags)(self.xdg_activation, 2, null(), 1, 0, ct.as_ptr(), self.surface) };
            self.flush_track();
            true
        }
        pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
            if self.xdg_state.is_null() { return None; }
            let st = unsafe { &*self.xdg_state };
            if let Some((w, h)) = st.bounds_logical { return Some((0, 0, w, h)); }
            st.output_phys.map(|(pw, ph)| {
                let s = f64::from(st.output_scale.max(1));
                (0, 0, (f64::from(pw) / s).floor().max(1.0) as u32, (f64::from(ph) / s).floor().max(1.0) as u32)
            })
        }
        pub(super) fn window_caps(&self) -> crate::WindowCaps {
            if self.is_nested || self.xdg_wm_base.is_null() {
                return crate::WindowCaps { windows: false, transient: false, positioning: false, backdrop: crate::Backdrop::Opaque };
            }
            let has_ext_blur = !self.ext_bg_mgr.is_null() && !self.xdg_state.is_null() && (unsafe { (*self.xdg_state).ext_bg_caps } & 1) != 0;
            let backdrop = if has_ext_blur || !self.kde_blur_mgr.is_null() { crate::Backdrop::Frosted } else { crate::Backdrop::Translucent };
            let transient = !self.xdg_toplevel.is_null() || (!self.zxdg_importer.is_null() && self.last_transient.is_some());
            crate::WindowCaps { windows: true, transient, positioning: false, backdrop }
        }
        pub(super) fn granted_backdrop(&self) -> crate::Backdrop { self.granted_backdrop }
        pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
            let g = crate::Backdrop::grant(requested, self.window_caps());
            self.apply_backdrop(g);
            self.granted_backdrop = g;
            g
        }
        fn make_surface_region(&self, lw: i32, lh: i32) -> Ptr {
            let r = unsafe { (self.marshal_flags)(self.compositor, 1, self.region_iface, self.compositor_ver, 0, null::<c_void>()) };
            if !r.is_null() {
                self.assign_queue(r);
                unsafe { (self.marshal_flags)(r, 1, null(), 1, 0, 0i32, 0i32, lw, lh) };
            }
            r
        }
        /// Applies the logical opaque or blur region `(lw, lh)` without committing `wl_surface`
        /// (callers either commit once after explicit mode switch or let the next buffer attach commit).
        /// Never caches `Some((lw, lh))` if region creation fails, so retries are never poisoned.
        fn set_backdrop_region(&mut self, backdrop: crate::Backdrop, lw: i32, lh: i32) -> bool {
            let r = self.make_surface_region(lw, lh);
            if r.is_null() { return false; }
            let applied = match backdrop {
                crate::Backdrop::Opaque => {
                    unsafe { (self.marshal_flags)(self.surface, 4, null(), self.compositor_ver, 0, r) };
                    true
                }
                crate::Backdrop::Frosted => {
                    if !self.ext_bg_surf.is_null() {
                        unsafe { (self.marshal_flags)(self.ext_bg_surf, 1, null(), 1, 0, r) };
                        true
                    } else if !self.kde_blur.is_null() {
                        unsafe {
                            (self.marshal_flags)(self.kde_blur, 1, null(), 1, 0, r);
                            (self.marshal_flags)(self.kde_blur, 0, null(), 1, 0);
                        }
                        true
                    } else {
                        false
                    }
                }
                crate::Backdrop::Translucent => false,
            };
            unsafe { (self.marshal_flags)(r, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY) };
            if applied { self.backdrop_region = Some((lw, lh)); }
            applied
        }
        fn apply_backdrop(&mut self, backdrop: crate::Backdrop) {
            if self.region_iface.is_null() { return; }
            unsafe {
                if !self.ext_bg_surf.is_null() { (self.marshal_flags)(self.ext_bg_surf, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.ext_bg_surf = null_mut(); }
                if !self.kde_blur.is_null() { (self.marshal_flags)(self.kde_blur, 2, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.kde_blur = null_mut(); }
            }
            self.backdrop_region = None;
            let (lw, lh) = wayland_surface_logical_extent(self.buf_w, self.buf_h, self.scale);
            match backdrop {
                crate::Backdrop::Opaque => { let _ = self.set_backdrop_region(backdrop, lw, lh); }
                crate::Backdrop::Translucent => {
                    unsafe { (self.marshal_flags)(self.surface, 4, null(), self.compositor_ver, 0, null::<c_void>()) };
                }
                crate::Backdrop::Frosted => {
                    unsafe { (self.marshal_flags)(self.surface, 4, null(), self.compositor_ver, 0, null::<c_void>()) };
                    if !self.ext_bg_mgr.is_null() && !self.xdg_state.is_null() && (unsafe { (*self.xdg_state).ext_bg_caps } & 1) != 0 {
                        let s = unsafe { (self.marshal_flags)(self.ext_bg_mgr, 1, protocol_interface::<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>(), 1, 0, null::<c_void>(), self.surface) };
                        if !s.is_null() { self.assign_queue(s); self.ext_bg_surf = s; }
                    } else if !self.kde_blur_mgr.is_null() {
                        let b = unsafe { (self.marshal_flags)(self.kde_blur_mgr, 0, (&KDE_BLUR_IFACE as *const WlInterface).cast(), 1, 0, null::<c_void>(), self.surface) };
                        if !b.is_null() { self.assign_queue(b); self.kde_blur = b; }
                    }
                    let _ = self.set_backdrop_region(backdrop, lw, lh);
                }
            }
            unsafe { (self.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0) };
            self.flush_track();
        }
        fn sync_backdrop_region(&mut self) {
            if self.surface.is_null() || self.region_iface.is_null() || !self.subsurface.is_null() || self.is_nested { return; }
            if let Some((lw, lh)) = plan_backdrop_region(self.granted_backdrop, self.buf_w, self.buf_h, self.scale, self.backdrop_region) {
                // Intentionally omit `wl_surface.commit()` here: committing scale/region before a new-sized
                // buffer is attached causes `wl_surface::invalid_size` / 1-frame stretch and races with Vulkan WSI.
                let _ = self.set_backdrop_region(self.granted_backdrop, lw, lh);
            }
        }
        pub(super) fn activate_with(&mut self, requestor_surface: Ptr, host_token: Option<&str>, intent: &crate::UserIntent) -> bool {
            if self.xdg_activation.is_null() || self.surface.is_null() { return false; }
            if let Some(tok) = host_token.or(self.last_activation_token.as_deref()) && let Ok(ct) = std::ffi::CString::new(tok) {
                unsafe { (self.marshal_flags)(self.xdg_activation, 2, null(), 1, 0, ct.as_ptr(), self.surface) };
                self.flush_track();
                return true;
            }
            let tok_obj = unsafe { (self.marshal_flags)(self.xdg_activation, 1, protocol_interface::<wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1>(), 1, 0, null::<c_void>()) };
            if tok_obj.is_null() { return false; }
            if !self.queue.is_null() && let Some(psq) = self.proxy_set_queue { unsafe { psq(tok_obj, self.queue) }; }
            let ctx = Box::into_raw(Box::new(WlActDone { marshal_flags: self.marshal_flags, activation: self.xdg_activation, target_surface: self.surface }));
            unsafe {
                (self.proxy_add_listener)(tok_obj, (&XDG_ACT_TOKEN_LISTENER as *const XdgActTokenListener).cast(), ctx.cast());
                if !self.seat.is_null() && intent.serial() != 0 { (self.marshal_flags)(tok_obj, 0, null(), 1, 0, intent.serial(), self.seat); }
                if !requestor_surface.is_null() { (self.marshal_flags)(tok_obj, 2, null(), 1, 0, requestor_surface); }
                (self.marshal_flags)(tok_obj, 3, null(), 1, 0);
            }
            self.flush_track();
            true
        }
        pub(super) fn set_visible(&mut self, visible: bool) {
            if self.surface.is_null() { return; }
            if !visible {
                unsafe {
                    (self.marshal_flags)(self.surface, 1, null(), self.compositor_ver, 0, null::<c_void>(), 0i32, 0i32);
                    (self.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                }
                self.flush_track();
            } else {
                let prev = 1 - (self.next_slot & 1);
                if !self.slots[prev].buffer.is_null() {
                    unsafe {
                        (self.marshal_flags)(self.surface, 1, null(), self.compositor_ver, 0, self.slots[prev].buffer, 0i32, 0i32);
                        (self.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                    }
                    self.flush_track();
                }
            }
        }
        pub(super) fn open_top_level(&self, req: &crate::WindowRequest, intent: &crate::UserIntent) -> Result<(Self, crate::Backdrop), WindowError> {
            let caps = self.window_caps();
            if !caps.windows { return Err(WindowError::WindowCreateFailed); }
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let wa = self.work_area().map(|(_, _, w, h)| (w, h));
            let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, wa);
            let s = self.scale.clamp(0.25, 8.0);
            let (pw, ph) = (((f64::from(lw) * s).round().max(1.0)) as u32, ((f64::from(lh) * s).round().max(1.0)) as u32);
            let mut child = Self::open_inner(Some(self.dpy as usize), 0, None, pw, ph, &req.title, &super::WindowOpenOptions { dock: None, backdrop: granted })?;
            if (child.scale - 1.0).abs() <= f64::EPSILON && (s - 1.0).abs() > f64::EPSILON { child.set_scale(s); }
            else if (child.scale - s).abs() > 1e-4 {
                let cs = child.scale.clamp(0.25, 8.0);
                child.resize((f64::from(lw) * cs).round().max(1.0) as u32, (f64::from(lh) * cs).round().max(1.0) as u32);
            }
            if !child.xdg_toplevel.is_null() {
                if !self.xdg_toplevel.is_null() {
                    unsafe { (child.marshal_flags)(child.xdg_toplevel, 1, null(), 1, 0, self.xdg_toplevel) };
                } else if let Some(h) = &self.last_transient {
                    let _ = child.set_transient(h);
                }
                let (mw, mh) = (req.min_size.0.max(1) as i32, req.min_size.1.max(1) as i32);
                unsafe { (child.marshal_flags)(child.xdg_toplevel, 8, null(), 1, 0, mw, mh) };
                if !req.resizable {
                    unsafe {
                        (child.marshal_flags)(child.xdg_toplevel, 8, null(), 1, 0, lw as i32, lh as i32);
                        (child.marshal_flags)(child.xdg_toplevel, 7, null(), 1, 0, lw as i32, lh as i32);
                    }
                }
            }
            let granted = child.granted_backdrop();
            if req.focus { let _ = child.activate_with(self.surface, self.last_activation_token.as_deref(), intent); }
            Ok((child, granted))
        }
        pub(super) fn initial_size(&self) -> (u32, u32) { (self.buf_w, self.buf_h) }
        pub(super) fn scale_factor(&self) -> f64 { self.scale }
        pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
            if self.dpy.is_null() || self.surface.is_null() { None } else { Some(RawSurfaceHandle::Wayland { display: self.dpy as usize, surface: self.surface as usize }) }
        }
        fn sync_surface_scale(&mut self) {
            if self.surface.is_null() { return; }
            let (buf_scale, dst) = surface_scale_plan(self.buf_w, self.buf_h, self.scale, !self.viewport.is_null(), self.compositor_ver);
            unsafe {
                if let Some(bs) = buf_scale { (self.marshal_flags)(self.surface, 8, null(), self.compositor_ver, 0, bs); }
                if let Some((lw, lh)) = dst { (self.marshal_flags)(self.viewport, 2, null(), 1, 0, lw, lh); }
            }
        }
        pub(super) fn set_scale(&mut self, scale: f64) {
            if scale.is_finite() && scale > 0.0 {
                self.scale = scale.clamp(0.25, 8.0);
                if !self.input.is_null() { unsafe { (*self.input).scale = self.scale as f32; (*self.input).pending_preferred_scale = None; } }
                if !self.xdg_state.is_null() { unsafe { (*self.xdg_state).scale = self.scale; } }
                self.sync_surface_scale();
                self.sync_backdrop_region();
                self.flush_track();
            }
        }
        pub(super) fn wake_fd(&self) -> Arc<WakeFd> { Arc::clone(&self.wake) }
        pub(super) fn clipboard_get(&self) -> Option<String> { self.clipboard.clone() }
        pub(super) fn clipboard_set(&mut self, text: &str) -> bool { self.clipboard = Some(text.to_owned()); true }

        fn alloc_slot(&mut self, idx: usize, w: u32, h: u32) -> Result<(), WindowError> {
            let mf = self.marshal_flags;
            self.slots[idx].destroy(mf);
            let stride = w.checked_mul(4).ok_or(WindowError::InvalidDimensions)?;
            let size = (stride as usize).checked_mul(h as usize).ok_or(WindowError::InvalidDimensions)?;
            let (size_i32, w_i32, h_i32, stride_i32) = (
                i32::try_from(size).map_err(|_| WindowError::InvalidDimensions)?,
                i32::try_from(w).map_err(|_| WindowError::InvalidDimensions)?,
                i32::try_from(h).map_err(|_| WindowError::InvalidDimensions)?,
                i32::try_from(stride).map_err(|_| WindowError::InvalidDimensions)?,
            );
            let fd = create_shm_fd(size)?;
            let ptr = unsafe { mmap(null_mut(), size, 3, 1, fd, 0) };
            if ptr.is_null() || ptr == (-1isize) as Ptr { unsafe { close(fd) }; return Err(WindowError::WindowCreateFailed); }
            self.slots[idx].fd = fd; self.slots[idx].ptr = ptr; self.slots[idx].size = size;
            let pool = unsafe { mf(self.shm, 0, self.shm_pool_iface, 1, 0, null::<c_void>(), fd, size_i32) };
            if pool.is_null() { self.slots[idx].destroy(mf); return Err(WindowError::WindowCreateFailed); }
            if !self.queue.is_null() && let Some(psq) = self.proxy_set_queue { unsafe { psq(pool, self.queue) }; }
            self.slots[idx].pool = pool;
            let buffer = unsafe { mf(pool, 0, self.buffer_iface, 1, 0, null::<c_void>(), 0i32, w_i32, h_i32, stride_i32, WL_SHM_FORMAT_ARGB8888) };
            if buffer.is_null() { self.slots[idx].destroy(mf); return Err(WindowError::WindowCreateFailed); }
            if !self.queue.is_null() && let Some(psq) = self.proxy_set_queue { unsafe { psq(buffer, self.queue) }; }
            unsafe { (self.proxy_add_listener)(buffer, (&WL_BUFFER_LISTENER as *const WlBufferListener).cast(), self.slots[idx].busy.cast()) };
            self.slots[idx].buffer = buffer; self.slots[idx].w = w; self.slots[idx].h = h; self.slots[idx].set_busy(false);
            Ok(())
        }
        fn dispatch_with_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
            if self.close_pending { return true; }
            if self.disconnected { return false; }
            unsafe {
                if !self.input.is_null() && (!(*self.input).events.is_empty() || !(*self.input).drops.events.is_empty()) { return true; }
                let (prepare, prepare_queue) = (self.prepare_read, self.prepare_read_queue);
                let (dispatch, dispatch_queue) = (self.dispatch_pending, self.dispatch_queue_pending);
                let prep = |d: Ptr, q: Ptr| -> c_int {
                    if !q.is_null() && let Some(prq) = prepare_queue { prq(d, q) } else { prepare(d) }
                };
                let disp = |d: Ptr, q: Ptr| -> c_int {
                    if !q.is_null() && let Some(dqp) = dispatch_queue { dqp(d, q) } else { dispatch(d) }
                };
                let mut dispatched = false;
                while prep(self.dpy, self.queue) != 0 {
                    let n = disp(self.dpy, self.queue);
                    if n < 0 { return false; }
                    if n > 0 { dispatched = true; }
                }
                if dispatched || (!self.input.is_null() && (!(*self.input).events.is_empty() || !(*self.input).drops.events.is_empty())) {
                    (self.cancel_read)(self.dpy);
                    return true;
                }
                self.flush_track();
                let fd = (self.get_fd)(self.dpy);
                let event_fd = self.event_fd().unwrap_or(fd);
                let (ready, wake_ready, mut wl_disc) = poll_two_fds(event_fd, &self.wake, timeout_ms);
                let mut wl_ready = ready;
                if event_fd != fd && ready {
                    let mut socket = PollFd { fd, events: POLLIN, revents: 0 };
                    poll(&mut socket, 1, 0);
                    wl_ready = socket.revents & POLLIN != 0;
                    wl_disc = socket.revents & (POLLHUP | POLLERR) != 0;
                }
                if wl_disc {
                    (self.cancel_read)(self.dpy);
                    self.disconnected = true;
                    self.close_pending = true;
                    return true;
                }
                if wl_ready {
                    let read_ok = (self.read_events)(self.dpy) == 0;
                    let disp_ok = disp(self.dpy, self.queue) >= 0;
                    (read_ok && disp_ok) || wake_ready
                } else {
                    (self.cancel_read)(self.dpy);
                    ready || wake_ready
                }
            }
        }
        pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool { self.dispatch_with_timeout(timeout_ms) }
        pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
            let (w, h) = (w.max(1), h.max(1));
            if w != self.buf_w || h != self.buf_h { self.resize(w, h); }
        }
        pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
            let ev_start = out.len();
            if !self.disconnected {
                let _ = self.dispatch_with_timeout(Some(0));
                self.flush_track();
            }
            if !self.xdg_state.is_null() {
                let st = unsafe { &mut *self.xdg_state };
                if let Some((w, h)) = st.pending_resize.take() { out.push(NativeEvent::Resize(w, h)); }
                if st.close_pending { st.close_pending = false; out.push(NativeEvent::CloseRequested); }
            }
            if self.close_pending {
                self.close_pending = false;
                out.push(NativeEvent::CloseRequested);
            }
            if self.sweep_outbound_sources(false) && !self.disconnected {
                self.flush_track();
            }
            if !self.input.is_null() {
                let st = unsafe { &mut *self.input };
                let pref = st.pending_preferred_scale.take();
                out.append(&mut st.events);
                if let Some(s) = pref {
                    self.scale = s;
                    if !self.xdg_state.is_null() { unsafe { (*self.xdg_state).scale = s; } }
                    self.sync_surface_scale();
                    self.sync_backdrop_region();
                    self.flush_track();
                }
            }
            if let Some((w, h)) = out[ev_start..].iter().rev().find_map(|e| match *e { NativeEvent::Resize(w, h) if w > 0 && h > 0 => Some((w, h)), _ => None }) {
                self.sync_configured_size(w, h);
            }
        }
        pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
            let mut chosen = None;
            for pass in 0..2 {
                let (first, second) = (self.next_slot & 1, 1 - (self.next_slot & 1));
                if !self.slots[first].is_busy() { chosen = Some(first); break; }
                if !self.slots[second].is_busy() { chosen = Some(second); break; }
                if pass == 0 { let _ = self.dispatch_with_timeout(Some(0)); }
            }
            let Some(idx) = chosen else { return Err(WindowError::PresentFailed); };
            if self.slots[idx].w != w || self.slots[idx].h != h || self.slots[idx].ptr.is_null() || self.slots[idx].buffer.is_null() {
                self.alloc_slot(idx, w, h).map_err(|_| WindowError::PresentFailed)?;
            }
            rgba_to_bgra(rgba, &mut self.bgra);
            if self.bgra.len() > self.slots[idx].size { return Err(WindowError::PresentFailed); }
            let buf = self.slots[idx].buffer;
            let dst = self.slots[idx].ptr.cast::<u8>();
            self.slots[idx].set_busy(true);
            self.buf_w = w; self.buf_h = h;
            self.sync_surface_scale();
            self.sync_backdrop_region();
            unsafe {
                std::ptr::copy_nonoverlapping(self.bgra.as_ptr(), dst, self.bgra.len());
                (self.marshal_flags)(self.surface, 1, null(), self.compositor_ver, 0, buf, 0i32, 0i32);
                let damage_op = if self.compositor_ver >= 4 { 9 } else { 2 };
                (self.marshal_flags)(self.surface, damage_op, null(), self.compositor_ver, 0, 0i32, 0i32, w as i32, h as i32);
                (self.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                if (self.flush)(self.dpy) < 0 { self.slots[idx].set_busy(false); return Err(WindowError::PresentFailed); }
            }
            self.next_slot = 1 - idx;
            Ok(())
        }
        pub(super) fn resize(&mut self, w: u32, h: u32) {
            let (w, h) = (w.max(1), h.max(1));
            if w != self.buf_w || h != self.buf_h {
                self.buf_w = w; self.buf_h = h;
                for idx in 0..2 { if !self.slots[idx].is_busy() { let _ = self.alloc_slot(idx, w, h); } }
            }
            self.sync_surface_scale();
            self.sync_backdrop_region();
            self.flush_track();
        }
        pub(super) fn is_dock_reserved(&self) -> bool { self.dock_reserved }
        pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> { self.dock_options.as_ref().map(|d| d.edge) }
        pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) {
            let Some(opts) = self.dock_options.as_mut() else { return; };
            opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
            if !self.layer_surface.is_null() {
                let (_, lw, lh, zone) = super::dock::wayland_layer_spec(opts.edge, opts.thickness_px);
                unsafe {
                    (self.marshal_flags)(self.layer_surface, 0, null(), self.layer_shell_ver, 0, lw, lh);
                    (self.marshal_flags)(self.layer_surface, 2, null(), self.layer_shell_ver, 0, zone);
                    (self.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                }
                self.flush_track();
            }
        }
    }
    impl Drop for WaylandWindow {
        fn drop(&mut self) {
            // Destroy all outbound wl_data_source proxies + icon surfaces strictly before tearing down input/data_manager/surface/queue/dpy.
            let _ = self.sweep_outbound_sources(true);
            let mf = self.marshal_flags;
            for slot in &mut self.slots {
                slot.destroy(mf);
                if !slot.busy.is_null() { unsafe { drop(Box::from_raw(slot.busy)); } slot.busy = null_mut(); }
            }
            unsafe {
                if !self.input.is_null() {
                    let st = &mut *self.input;
                    st.drops.destroy(mf, self.proxy_destroy);
                    st.cursor.destroy(mf);
                    for proxy in [st.pointer, st.keyboard] {
                        if !proxy.is_null() {
                            if st.seat_ver >= 3 { mf(proxy, if proxy == st.pointer { 1 } else { 0 }, null(), st.seat_ver, WL_MARSHAL_FLAG_DESTROY); }
                            else { (self.proxy_destroy)(proxy); }
                        }
                    }
                }
                if !self.cursor_manager.is_null() { mf(self.cursor_manager, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); }
                if !self.data_manager.is_null() { (self.proxy_destroy)(self.data_manager); }
                if !self.seat.is_null() { (self.proxy_destroy)(self.seat); self.seat = null_mut(); }
                if !self.layer_surface.is_null() { mf(self.layer_surface, 7, null(), self.layer_shell_ver.max(1), WL_MARSHAL_FLAG_DESTROY); self.layer_surface = null_mut(); }
                if !self.layer_shell.is_null() {
                    if self.layer_shell_ver >= 3 { mf(self.layer_shell, 1, null(), self.layer_shell_ver, WL_MARSHAL_FLAG_DESTROY); }
                    else { (self.proxy_destroy)(self.layer_shell); }
                    self.layer_shell = null_mut();
                }
                for entry_ptr in self.outputs.drain(..) {
                    let entry = Box::from_raw(entry_ptr);
                    if !entry.xdg_output.is_null() { mf(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); }
                    if !entry.proxy.is_null() {
                        if entry.ver >= 3 { mf(entry.proxy, 0, null(), entry.ver, WL_MARSHAL_FLAG_DESTROY); }
                        else { (self.proxy_destroy)(entry.proxy); }
                    }
                }
                if !self.xdg_output_mgr.is_null() { mf(self.xdg_output_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.xdg_output_mgr = null_mut(); }
                if !self.ext_bg_surf.is_null() { mf(self.ext_bg_surf, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.ext_bg_surf = null_mut(); }
                if !self.ext_bg_mgr.is_null() { mf(self.ext_bg_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.ext_bg_mgr = null_mut(); }
                if !self.kde_blur.is_null() { mf(self.kde_blur, 2, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.kde_blur = null_mut(); }
                if !self.kde_blur_mgr.is_null() { (self.proxy_destroy)(self.kde_blur_mgr); self.kde_blur_mgr = null_mut(); }
                if !self.zxdg_imported.is_null() { mf(self.zxdg_imported, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.zxdg_imported = null_mut(); }
                if !self.zxdg_importer.is_null() { mf(self.zxdg_importer, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.zxdg_importer = null_mut(); }
                if !self.xdg_activation.is_null() { mf(self.xdg_activation, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.xdg_activation = null_mut(); }
                if !self.clap_embedded.is_null() { mf(self.clap_embedded, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.clap_embedded = null_mut(); }
                if !self.clap_embed.is_null() { mf(self.clap_embed, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.clap_embed = null_mut(); }
                if !self.xdg_toplevel.is_null() { mf(self.xdg_toplevel, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.xdg_toplevel = null_mut(); }
                if !self.xdg_surface.is_null() { mf(self.xdg_surface, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.xdg_surface = null_mut(); }
                if !self.xdg_wm_base.is_null() { mf(self.xdg_wm_base, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.xdg_wm_base = null_mut(); }
                if !self.frac_scale.is_null() { mf(self.frac_scale, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.frac_scale = null_mut(); }
                if !self.viewport.is_null() { mf(self.viewport, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.viewport = null_mut(); }
                if !self.frac_mgr.is_null() { mf(self.frac_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.frac_mgr = null_mut(); }
                if !self.viewporter.is_null() { mf(self.viewporter, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.viewporter = null_mut(); }
                if !self.xdg_state.is_null() { drop(Box::from_raw(self.xdg_state)); self.xdg_state = null_mut(); }
                if !self.input.is_null() {
                    drop(Box::from_raw(self.input));
                    self.input = null_mut();
                }
                if !self.subsurface.is_null() { mf(self.subsurface, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.subsurface = null_mut(); }
                if !self.surface.is_null() { mf(self.surface, 0, null(), self.compositor_ver, WL_MARSHAL_FLAG_DESTROY); self.surface = null_mut(); }
                if !self.subcompositor.is_null() { mf(self.subcompositor, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY); self.subcompositor = null_mut(); }
                if !self.shm.is_null() { (self.proxy_destroy)(self.shm); self.shm = null_mut(); }
                if !self.compositor.is_null() { (self.proxy_destroy)(self.compositor); self.compositor = null_mut(); }
                if !self.queue.is_null() && let Some(qd) = self.queue_destroy { qd(self.queue); self.queue = null_mut(); }
                if !self.dpy.is_null() {
                    if self.owns_display { (self.disconnect)(self.dpy); } else { let _ = (self.flush)(self.dpy); }
                    self.dpy = null_mut();
                }
                if !self.lib.is_null() { dlclose(self.lib); self.lib = null_mut(); }
            }
        }
    }
}
#[cfg(target_os = "linux")] pub use linux::probe_linux_display_libs;

#[cfg(any(target_os = "windows", test))]
fn decode_win32_unicode_clipboard(words: &[u16]) -> Option<String> {
    let nul = words.iter().position(|&w| w == 0)?;
    String::from_utf16(&words[..nul]).ok()
}

#[cfg(target_os = "windows")]
mod win32 {
    use super::{NativeCursor, NativeEvent, NativeKey, NativeMods, RawSurfaceHandle, WindowError, rgba_to_bgra};
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Once};
    type Ptr = *mut c_void;

    use windows_sys::Win32::{
        Foundation::{CloseHandle, FreeLibrary, GlobalFree, RECT},
        Graphics::Gdi::{BeginPaint, EndPaint, GetDC, GetDeviceCaps, GetMonitorInfoW, LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData},
            LibraryLoader::{GetModuleHandleExW, GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Threading::{CreateEventW, SetEvent},
        },
        UI::{
            Input::KeyboardAndMouse::{GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA, DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, SHAppBarMessage},
            WindowsAndMessaging::{
                AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor, GetClientRect,
                GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, LoadCursorW, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassW, SWP_NOACTIVATE, SetCursor,
                SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
                TranslateMessage, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
            },
        },
    };

    #[repr(C)] struct Margins { left: i32, right: i32, top: i32, bottom: i32 }

    #[derive(Debug)]
    pub(super) struct Win32Wake(Ptr);
    unsafe impl Send for Win32Wake {}
    unsafe impl Sync for Win32Wake {}
    impl Win32Wake {
        fn new() -> Self { Self(unsafe { CreateEventW(null_mut(), 0, 0, null()) }) }
        fn raw(&self) -> Ptr { self.0 }
        pub(super) fn wake(&self) { if !self.0.is_null() { unsafe { SetEvent(self.0) }; } }
    }
    impl Drop for Win32Wake {
        fn drop(&mut self) { if !self.0.is_null() { unsafe { CloseHandle(self.0) }; self.0 = null_mut(); } }
    }

    struct Win32State {
        events: Vec<NativeEvent>, file_drops: Vec<crate::dnd::InboundDropEvent>, scale: f64,
        tracking_mouse: bool, captured_mask: u8, last_pos: (f32, f32), lbutton_up_seq: u64,
        high_surrogate: Option<u16>, cursor: Ptr, alive: bool, style: u32, ex_style: u32, min_logical: Option<(u32, u32)>,
        /// The host window unclaimed keys are posted to.
        parent: Ptr, keys: crate::keys::KeyGate,
        /// The last key press went to the host: drop the `WM_CHAR` it made here.
        skip_char: bool,
    }

    /// The text a key press will type: the `WM_CHAR` `TranslateMessage` already queued for it.
    fn pending_char(hwnd: Ptr) -> String {
        let mut m = MSG::default();
        if unsafe { PeekMessageW(&mut m, hwnd, 0x0102, 0x0102, 0) } == 0 { return String::new(); }
        char::from_u32((m.wParam & 0xFFFF) as u32).filter(|c| !c.is_control()).map_or_else(String::new, |c| c.to_string())
    }

    /// Whether the editor keeps a key message. One it does not keep is posted to
    /// the host's window, as a JUCE editor does, so the host's accelerators see it.
    fn admit_key(hwnd: Ptr, st: &mut Win32State, msg: u32, wp: usize, lp: isize) -> bool {
        let (pressed, key, mods) = (matches!(msg, 0x0100 | 0x0104), win_vk(wp as u32), win_mods());
        let text = if pressed { pending_char(hwnd) } else { String::new() };
        let kept = st.keys.admit(key, &text, mods, pressed);
        if pressed { st.skip_char = !kept; }
        if !kept {
            unsafe { PostMessageW(st.parent, msg, wp, lp) };
            st.events.push(NativeEvent::KeyPassed { key, mods, pressed, xkb: None });
        }
        kept
    }

    fn scale_for_dpi(dpi: u32) -> f64 { (f64::from(dpi) / 96.0).clamp(1.0, 4.0) }

    fn user32_proc(name: &std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
        let h = unsafe { GetModuleHandleW(windows_sys::w!("user32.dll")) };
        if h.is_null() { None } else { unsafe { GetProcAddress(h, name.as_ptr().cast()) } }
    }
    fn dpi_for_window(hwnd: Ptr) -> u32 {
        if let Some(f) = user32_proc(c"GetDpiForWindow") {
            // SAFETY: `user32!GetDpiForWindow` matches `extern "system" fn(HWND) -> u32`.
            let f: unsafe extern "system" fn(Ptr) -> u32 = unsafe { std::mem::transmute(f) };
            let dpi = unsafe { f(hwnd) };
            if dpi > 0 { return dpi; }
        }
        let dc = unsafe { GetDC(hwnd) };
        let dpi = if dc.is_null() { 0 } else { let d = unsafe { GetDeviceCaps(dc, LOGPIXELSX as i32) }; unsafe { ReleaseDC(hwnd, dc) }; d };
        if dpi > 0 { dpi as u32 } else { 96 }
    }
    fn adjust_window_rect_for_dpi(rect: *mut RECT, style: u32, menu: i32, ex_style: u32, dpi: u32) -> i32 {
        if let Some(f) = user32_proc(c"AdjustWindowRectExForDpi") {
            // SAFETY: `user32!AdjustWindowRectExForDpi` matches `(LPRECT, DWORD, BOOL, DWORD, UINT) -> BOOL`.
            let f: unsafe extern "system" fn(*mut RECT, u32, i32, u32, u32) -> i32 = unsafe { std::mem::transmute(f) };
            return unsafe { f(rect, style, menu, ex_style, dpi) };
        }
        unsafe { AdjustWindowRectEx(rect, style, menu, ex_style) }
    }

    fn outer_bounds(style: u32, ex_style: u32, dpi: u32, width: u32, height: u32) -> RECT {
        let mut rect = RECT { left: 0, top: 0, right: width.min(i32::MAX as u32) as i32, bottom: height.min(i32::MAX as u32) as i32 };
        let _ = adjust_window_rect_for_dpi(&mut rect, style, 0, ex_style, dpi.max(96));
        rect
    }
    fn physical(size: (u32, u32), scale: f64) -> (u32, u32) {
        ((f64::from(size.0) * scale).round() as u32, (f64::from(size.1) * scale).round() as u32)
    }
    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
    fn class_name() -> Vec<u16> { wide(&format!("MorfNativeWindow_{:x}", wnd_proc as *const () as usize)) }
    fn client_size(hwnd: Ptr) -> (u32, u32) {
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) };
        (rect.right.max(1) as u32, rect.bottom.max(1) as u32)
    }

    struct Dwm(Ptr);
    impl Dwm {
        fn load() -> Self { Self(unsafe { LoadLibraryExW(wide("dwmapi.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }) }
        fn apply(&self, hwnd: Ptr, requested: crate::Backdrop) -> crate::Backdrop {
            use crate::Backdrop::{Frosted, Opaque, Translucent};
            if self.0.is_null() { return Opaque; }
            // SAFETY: the DLL remains loaded, and each signature matches the named export.
            unsafe {
                let Some(extend) = GetProcAddress(self.0, c"DwmExtendFrameIntoClientArea".as_ptr().cast()) else { return Opaque; };
                let extend: unsafe extern "system" fn(Ptr, *const Margins) -> i32 = std::mem::transmute(extend);
                let set_attr = GetProcAddress(self.0, c"DwmSetWindowAttribute".as_ptr().cast()).map(|f| std::mem::transmute::<_, unsafe extern "system" fn(Ptr, u32, *const u32, u32) -> i32>(f));
                if requested != Frosted && let Some(sa) = set_attr { let _ = sa(hwnd, 38, &1, 4); }
                if requested == Opaque {
                    let _ = extend(hwnd, &Margins { left: 0, right: 0, top: 0, bottom: 0 });
                    return Opaque;
                }
                if extend(hwnd, &Margins { left: -1, right: -1, top: -1, bottom: -1 }) < 0 { return Opaque; }
                if requested == Frosted && let Some(sa) = set_attr && sa(hwnd, 38, &3, 4) >= 0 { return Frosted; }
            }
            Translucent
        }
    }
    impl Drop for Dwm { fn drop(&mut self) { if !self.0.is_null() { unsafe { FreeLibrary(self.0) }; } } }
    fn win_mods() -> NativeMods {
        let down = |vk: i32| (unsafe { GetKeyState(vk) } as u16 & 0x8000) != 0;
        NativeMods { shift: down(0x10), ctrl: down(0x11), alt: down(0x12), meta: down(0x5B) || down(0x5C) }
    }
    fn win_vk(vk: u32) -> NativeKey {
        match vk {
            0x08 => NativeKey::Backspace, 0x09 => NativeKey::Tab, 0x0D => NativeKey::Enter,
            0x1B => NativeKey::Escape, 0x20 => NativeKey::Space, 0x21 => NativeKey::PageUp,
            0x22 => NativeKey::PageDown, 0x23 => NativeKey::End, 0x24 => NativeKey::Home,
            0x25 => NativeKey::Left, 0x26 => NativeKey::Up, 0x27 => NativeKey::Right,
            0x28 => NativeKey::Down, 0x2E => NativeKey::Delete,
            0x30..=0x39 | 0x41..=0x5A => NativeKey::Char((vk as u8 as char).to_ascii_lowercase()),
            _ => NativeKey::Unknown(vk),
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: Ptr, msg: u32, wp: usize, lp: isize) -> isize {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, -21) } as *mut Win32State;
        if ptr.is_null() { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; }
        let (x, y) = ((lp as i16) as f32, ((lp >> 16) as i16) as f32);
        match msg {
            0x0005 if wp != 1 => {
                let (w, h) = client_size(hwnd);
                unsafe { &mut *ptr }.events.push(NativeEvent::Resize(w, h));
                0
            }
            0x0020 if lp & 0xFFFF == 1 => { unsafe { SetCursor((*ptr).cursor) }; 1 }
            0x0024 => {
                let st = unsafe { &*ptr };
                if let Some(min) = st.min_logical {
                    let (w, h) = physical(min, st.scale);
                    let bounds = outer_bounds(st.style, st.ex_style, (st.scale * 96.0).round() as u32, w, h);
                    let info = unsafe { &mut *(lp as *mut MINMAXINFO) };
                    info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(bounds.right - bounds.left);
                    info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(bounds.bottom - bounds.top);
                }
                0
            }
            0x0082 => {
                unsafe {
                    (*ptr).alive = false;
                    (*ptr).events.push(NativeEvent::CloseRequested);
                    SetWindowLongPtrW(hwnd, -21, 0);
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            0x02E0 | 0x02E3 => {
                let scale = scale_for_dpi(if msg == 0x02E0 { (wp & 0xFFFF) as u32 } else { dpi_for_window(hwnd) });
                let top_level = {
                    let st = unsafe { &mut *ptr };
                    if st.scale != scale { st.scale = scale; st.events.push(NativeEvent::ScaleChanged(scale)); }
                    st.style & 0x4000_0000 == 0
                };
                if msg == 0x02E0 && top_level && lp != 0 {
                    let rc = unsafe { &*(lp as *const RECT) };
                    unsafe { SetWindowPos(hwnd, null_mut(), rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, 0x0014) };
                }
                0
            }
            0x0200 => {
                let need_track = {
                    let st = unsafe { &mut *ptr };
                    st.last_pos = (x, y);
                    if !st.tracking_mouse { st.tracking_mouse = true; true } else { false }
                };
                if need_track {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: 2, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { TrackMouseEvent(&mut tme) };
                    unsafe { &mut *ptr }.events.push(NativeEvent::PointerEnter);
                }
                let mods = win_mods();
                unsafe { &mut *ptr }.events.push(NativeEvent::PointerMove(x, y, mods));
                0
            }
            0x02A3 => { { let st = unsafe { &mut *ptr }; st.tracking_mouse = false; st.events.push(NativeEvent::PointerLeave); } 0 }
            0x0215 => { unsafe { &mut *ptr }.captured_mask = 0; 0 }
            0x0201 | 0x0204 | 0x0207 => {
                let (btn, bit) = match msg { 0x0201 => (1u8, 1u8), 0x0204 => (3, 2), _ => (2, 4) };
                let need_cap = {
                    let st = unsafe { &mut *ptr };
                    st.last_pos = (x, y);
                    let was_zero = st.captured_mask == 0;
                    st.captured_mask |= bit;
                    was_zero
                };
                if need_cap { unsafe { SetCapture(hwnd) }; }
                let mods = win_mods();
                unsafe { &mut *ptr }.events.push(NativeEvent::PointerDown(btn, x, y, mods));
                0
            }
            0x0202 | 0x0205 | 0x0208 => {
                let (btn, bit) = match msg { 0x0202 => (1u8, 1u8), 0x0205 => (3, 2), _ => (2, 4) };
                let need_rel = {
                    let st = unsafe { &mut *ptr };
                    st.last_pos = (x, y);
                    if msg == 0x0202 { st.lbutton_up_seq = st.lbutton_up_seq.wrapping_add(1); }
                    let had_cap = st.captured_mask != 0;
                    st.captured_mask &= !bit;
                    had_cap && st.captured_mask == 0
                };
                if need_rel { unsafe { ReleaseCapture() }; }
                let mods = win_mods();
                unsafe { &mut *ptr }.events.push(NativeEvent::PointerUp(btn, x, y, mods));
                0
            }
            0x020A => { let mods = win_mods(); unsafe { &mut *ptr }.events.push(NativeEvent::Wheel(0.0, f32::from((wp >> 16) as i16) / 120.0, mods)); 0 }
            0x020E => { let mods = win_mods(); unsafe { &mut *ptr }.events.push(NativeEvent::Wheel(f32::from((wp >> 16) as i16) / 120.0, 0.0, mods)); 0 }
            0x0100 | 0x0104 => {
                let st = unsafe { &mut *ptr };
                if !admit_key(hwnd, st, msg, wp, lp) { return 0; }
                st.events.push(NativeEvent::KeyDown { key: win_vk(wp as u32), text: String::new(), mods: win_mods() });
                if msg == 0x0104 { unsafe { DefWindowProcW(hwnd, msg, wp, lp) } } else { 0 }
            }
            0x0102 => {
                let code = (wp & 0xFFFF) as u16;
                let st = unsafe { &mut *ptr };
                if std::mem::take(&mut st.skip_char) { return 0; }
                let ch_opt = if (0xD800..=0xDBFF).contains(&code) {
                    st.high_surrogate = Some(code);
                    None
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    st.high_surrogate.take().and_then(|hi| String::from_utf16(&[hi, code]).ok()).and_then(|s| s.chars().next())
                } else {
                    st.high_surrogate = None;
                    char::from_u32(u32::from(code))
                };
                if let Some(ch) = ch_opt && !ch.is_control() {
                    let mods = win_mods();
                    if let Some(NativeEvent::KeyDown { text, .. }) = st.events.last_mut() && text.is_empty() {
                        text.push(ch);
                    } else {
                        st.events.push(NativeEvent::KeyDown { key: NativeKey::Char(ch), text: ch.to_string(), mods });
                    }
                }
                0
            }
            0x0101 | 0x0105 => {
                let st = unsafe { &mut *ptr };
                if !admit_key(hwnd, st, msg, wp, lp) { return 0; }
                st.events.push(NativeEvent::KeyUp { key: win_vk(wp as u32), mods: win_mods() });
                if msg == 0x0105 { unsafe { DefWindowProcW(hwnd, msg, wp, lp) } } else { 0 }
            }
            0x0007 => { unsafe { &mut *ptr }.events.push(NativeEvent::FocusChanged(true)); 0 }
            0x0008 => { let st = unsafe { &mut *ptr }; st.high_surrogate = None; st.events.push(NativeEvent::FocusChanged(false)); 0 }
            0x000F => {
                let mut ps = PAINTSTRUCT::default();
                unsafe { BeginPaint(hwnd, &mut ps); EndPaint(hwnd, &ps); }
                unsafe { &mut *ptr }.events.push(NativeEvent::Expose);
                0
            }
            0x0014 => 1,
            0x0233 => {
                let (hdrop, mut pt) = (wp as Ptr, windows_sys::Win32::Foundation::POINT::default());
                unsafe { DragQueryPoint(hdrop, &mut pt) };
                let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, null_mut(), 0) };
                let mut paths = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let len = unsafe { DragQueryFileW(hdrop, i, null_mut(), 0) } as usize;
                    let mut buf = vec![0u16; len + 1];
                    let got = unsafe { DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) } as usize;
                    if let Ok(s) = String::from_utf16(&buf[..got]) && !s.is_empty() { paths.push(s); }
                }
                unsafe { DragFinish(hdrop) };
                if !paths.is_empty() {
                    let st = unsafe { &mut *ptr };
                    st.file_drops.push(crate::dnd::InboundDropEvent::Hover { x: pt.x as f32, y: pt.y as f32 });
                    st.file_drops.push(crate::dnd::InboundDropEvent::Drop(crate::dnd::DropData::Files(paths)));
                }
                0
            }
            0x0010 => { unsafe { &mut *ptr }.events.push(NativeEvent::CloseRequested); 0 }
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    pub(super) struct Win32Window { hinstance: Ptr, hwnd: Ptr, parent: Ptr, state: *mut Win32State, wake: Arc<Win32Wake>, bgra: Vec<u8>, dock_options: Option<crate::shell::DockOptions>, dock_reserved: bool, granted_backdrop: crate::Backdrop }
    impl std::fmt::Debug for Win32Window { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("Win32Window").field("hwnd", &self.hwnd).finish() } }
    impl Win32Window {
        pub(super) fn open_with_options(parent: usize, w: u32, h: u32, title: &str, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
            let cls = class_name();
            let mut inst: Ptr = null_mut();
            if unsafe { GetModuleHandleExW(0x0000_0004 | 0x0000_0002, wnd_proc as *const () as *const u16, &mut inst) } == 0 {
                inst = unsafe { GetModuleHandleW(null()) };
            }
            static REG: Once = Once::new();
            REG.call_once(|| {
                let wc = WNDCLASSW { style: 0x0003, lpfnWndProc: Some(wnd_proc), hInstance: inst, lpszClassName: cls.as_ptr(), ..Default::default() };
                unsafe { RegisterClassW(&wc) };
            });
            let ttl: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let is_dock = parent == 0 && options.dock.is_some();
            let (style, ex_style) = if is_dock {
                (WS_POPUP | WS_CLIPCHILDREN, WS_EX_TOOLWINDOW | WS_EX_TOPMOST)
            } else if parent != 0 {
                (0x5600_0000, 0)
            } else {
                (0x00CF_0000, 0)
            };
            let hwnd = unsafe { CreateWindowExW(ex_style, cls.as_ptr(), ttl.as_ptr(), style, 0, 0, w as i32, h as i32, parent as Ptr, null_mut(), inst, null_mut()) };
            if hwnd.is_null() { return Err(WindowError::WindowCreateFailed); }
            let mut window = Self::from_hwnd(hwnd, inst, parent as Ptr, (style & !WS_VISIBLE, ex_style), None, Arc::new(Win32Wake::new()));
            if is_dock && let Some(opts) = &options.dock {
                window.dock_options = Some(crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone()));
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: 0x0400 + 42, ..Default::default() };
                window.dock_reserved = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
                let _ = window.apply_appbar();
            } else if parent == 0 {
                window.resize(w, h);
            }
            if parent == 0 && options.backdrop != crate::Backdrop::Opaque { let _ = window.set_backdrop(options.backdrop); }
            unsafe { ShowWindow(hwnd, 5); }
            Ok(window)
        }
        fn apply_appbar(&mut self) -> Option<(u32, u32)> {
            let opts = self.dock_options.as_ref()?;
            let mon_rect = unsafe {
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
                    (mi.rcMonitor.left, mi.rcMonitor.top, mi.rcMonitor.right, mi.rcMonitor.bottom)
                } else { (0, 0, 1920, 1080) }
            };
            let (u_edge, (mut rl, mut rt, mut rr, mut rb)) = super::dock::win32_appbar_edge_and_rect(opts.edge, opts.thickness_px, mon_rect);
            if self.dock_reserved {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, uEdge: u_edge, rc: RECT { left: rl, top: rt, right: rr, bottom: rb }, ..Default::default() };
                unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut abd); }
                let thick = super::dock::clamp_dock_thickness(opts.thickness_px) as i32;
                match opts.edge {
                    crate::shell::DockEdge::Left => abd.rc.right = abd.rc.left.saturating_add(thick),
                    crate::shell::DockEdge::Right => abd.rc.left = abd.rc.right.saturating_sub(thick),
                    crate::shell::DockEdge::Top => abd.rc.bottom = abd.rc.top.saturating_add(thick),
                    crate::shell::DockEdge::Bottom => abd.rc.top = abd.rc.bottom.saturating_sub(thick),
                }
                unsafe { SHAppBarMessage(ABM_SETPOS, &mut abd); }
                (rl, rt, rr, rb) = (abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
            }
            let (pw, ph) = (rr.saturating_sub(rl).max(1), rb.saturating_sub(rt).max(1));
            unsafe { SetWindowPos(self.hwnd, HWND_TOPMOST, rl, rt, pw, ph, SWP_NOACTIVATE); }
            Some((pw as u32, ph as u32))
        }
        pub(super) fn granted_backdrop(&self) -> crate::Backdrop { self.granted_backdrop }
        pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
            let is_top_level = (unsafe { (*self.state).style } & 0x4000_0000) == 0;
            self.granted_backdrop = if is_top_level { Dwm::load().apply(self.hwnd, requested) } else { crate::Backdrop::Opaque };
            self.granted_backdrop
        }
        pub(super) fn is_dock_reserved(&self) -> bool { self.dock_reserved }
        pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> { self.dock_options.as_ref().map(|d| d.edge) }
        pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
            let opts = self.dock_options.as_mut()?;
            opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
            self.apply_appbar()
        }
        fn from_hwnd(hwnd: Ptr, hinstance: Ptr, parent: Ptr, (style, ex_style): (u32, u32), min_logical: Option<(u32, u32)>, wake: Arc<Win32Wake>) -> Self {
            let scale = scale_for_dpi(dpi_for_window(hwnd));
            let cursor = unsafe { LoadCursorW(null_mut(), 32512 as *const u16) };
            let state = Box::into_raw(Box::new(Win32State { events: Vec::new(), file_drops: Vec::new(), scale,
                tracking_mouse: false, captured_mask: 0, last_pos: (0.0, 0.0), lbutton_up_seq: 0,
                high_surrogate: None, cursor, alive: true, style, ex_style, min_logical,
                parent, keys: crate::keys::KeyGate::default(), skip_char: false }));
            unsafe { SetWindowLongPtrW(hwnd, -21, state as isize); DragAcceptFiles(hwnd, 1); }
            Self { hinstance, hwnd, parent, state, wake, bgra: Vec::new(), dock_options: None, dock_reserved: false, granted_backdrop: crate::Backdrop::Opaque }
        }
        pub(super) fn prepare_outbound_drag(&mut self) -> u64 {
            // Drop `&mut Win32State` before `ReleaseCapture()` because Win32 synchronously
            // dispatches `WM_CAPTURECHANGED` to `wnd_proc` on the same thread.
            let had_cap = {
                let st = unsafe { &mut *self.state };
                let had = st.captured_mask != 0;
                st.captured_mask = 0;
                had
            };
            if had_cap || unsafe { GetCapture() } == self.hwnd {
                unsafe { ReleaseCapture() };
            }
            unsafe { (*self.state).lbutton_up_seq }
        }
        pub(super) fn finish_outbound_drag(&mut self, pre_up_seq: u64) {
            let st = unsafe { &mut *self.state };
            st.captured_mask &= !1;
            if super::dnd_outbound::win32_should_synthesize_lmb_up(pre_up_seq, st.lbutton_up_seq, unsafe { GetKeyState(0x01) }) {
                let (lx, ly) = st.last_pos;
                st.events.push(NativeEvent::PointerUp(1, lx, ly, win_mods()));
                self.wake.wake();
            }
        }
        pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
            unsafe { (*self.state).alive }.then_some(RawSurfaceHandle::Win32 { hinstance: self.hinstance as usize, hwnd: self.hwnd as usize })
        }
        pub(super) fn initial_size(&self) -> (u32, u32) { client_size(self.hwnd) }
        pub(super) fn wake(&self) -> Arc<Win32Wake> { Arc::clone(&self.wake) }
        pub(super) fn scale_factor(&self) -> f64 { unsafe { (*self.state).scale } }
        pub(super) fn set_title(&mut self, title: &str) {
            if !unsafe { (*self.state).alive } { return; }
            let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            unsafe { SetWindowTextW(self.hwnd, wide.as_ptr()) };
        }
        pub(super) fn set_visible(&mut self, visible: bool) { if unsafe { (*self.state).alive } { unsafe { ShowWindow(self.hwnd, if visible { 4 } else { 0 }) }; } }
        pub(super) fn focus(&mut self) -> bool { unsafe { (*self.state).alive && SetForegroundWindow(self.hwnd) != 0 } }
        pub(super) fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
            let mon = unsafe { MonitorFromWindow(self.hwnd, 2) };
            if mon.is_null() { return None; }
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if unsafe { GetMonitorInfoW(mon, &mut mi) } == 0 { return None; }
            let s = if scale.is_finite() && scale > 0.0 { scale } else { self.scale_factor().max(1.0) };
            let RECT { left: l, top: t, right: r, bottom: b } = mi.rcWork;
            Some(((f64::from(l) / s).round() as i32, (f64::from(t) / s).round() as i32, (f64::from((r - l).max(1)) / s).floor().max(1.0) as u32, (f64::from((b - t).max(1)) / s).floor().max(1.0) as u32))
        }
        pub(super) fn window_caps(&self) -> crate::WindowCaps {
            let dwm = Dwm::load();
            crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop: if dwm.0.is_null() { crate::Backdrop::Opaque } else { crate::Backdrop::Frosted } }
        }
        pub(super) fn open_top_level(&self, req: &crate::WindowRequest) -> Result<(Self, crate::Backdrop), WindowError> {
            let caps = self.window_caps();
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let s = self.scale_factor().max(1.0);
            let wa = self.work_area_for_scale(s).unwrap_or((0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1));
            let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
            let mut rc = RECT::default();
            let _ = unsafe { GetWindowRect(self.hwnd, &mut rc) };
            let ed = ((f64::from(rc.left) / s).round() as i32, (f64::from(rc.top) / s).round() as i32, (f64::from((rc.right - rc.left).max(1)) / s).round() as u32, (f64::from((rc.bottom - rc.top).max(1)) / s).round() as u32);
            let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), ed, wa);
            let (px, py, pw, ph) = ((f64::from(lx) * s).round() as i32, (f64::from(ly) * s).round() as i32, (f64::from(lw) * s).round().max(1.0) as u32, (f64::from(lh) * s).round().max(1.0) as u32);
            let owner = unsafe { let a = GetAncestor(if !self.parent.is_null() { self.parent } else { self.hwnd }, 2); if a.is_null() { self.hwnd } else { a } };
            let cls = class_name();
            let ttl: Vec<u16> = req.title.encode_utf16().chain(Some(0)).collect();
            let style = 0x00C8_0000 | if req.resizable { 0x0004_0000 } else { 0 };
            let ex_style = 0x0000_0080;
            let bounds = outer_bounds(style, ex_style, dpi_for_window(self.hwnd), pw, ph);
            let hwnd = unsafe { CreateWindowExW(ex_style, cls.as_ptr(), ttl.as_ptr(), style, px, py, bounds.right - bounds.left, bounds.bottom - bounds.top, owner, null_mut(), self.hinstance, null_mut()) };
            if hwnd.is_null() { return Err(WindowError::WindowCreateFailed); }
            let mut child = Self::from_hwnd(hwnd, self.hinstance, owner, (style, ex_style), Some((req.min_size.0.max(1), req.min_size.1.max(1))), Arc::clone(&self.wake));
            let granted = Dwm::load().apply(hwnd, granted);
            child.granted_backdrop = granted;
            unsafe { ShowWindow(hwnd, if req.focus { 5 } else { 4 }); }
            Ok((child, granted))
        }
        pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
            if unsafe { (*self.state).alive } { unsafe { (*self.state).keys.set(claims, !self.parent.is_null()) }; }
        }
        pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
            if !unsafe { (*self.state).alive } { return; }
            unsafe {
                if focused { SetFocus(self.hwnd); }
                else if GetFocus() == self.hwnd { SetFocus(self.parent); }
            }
        }
        pub(super) fn clipboard_get(&self) -> Option<String> {
            if unsafe { IsClipboardFormatAvailable(13) } == 0 { return None; }
            if unsafe { OpenClipboard(self.hwnd) } == 0 { return None; }
            let mut res = None;
            let h = unsafe { GetClipboardData(13) };
            if !h.is_null() {
                let max_words = (unsafe { GlobalSize(h) } / 2).min(524_288);
                if max_words > 0 {
                    let p = unsafe { GlobalLock(h) }.cast::<u16>();
                    if !p.is_null() {
                        let words = unsafe { std::slice::from_raw_parts(p, max_words) };
                        res = super::decode_win32_unicode_clipboard(words);
                        unsafe { GlobalUnlock(h) };
                    }
                }
            }
            unsafe { CloseClipboard() };
            res
        }
        pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
            let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            if unsafe { OpenClipboard(self.hwnd) } == 0 { return false; }
            unsafe { EmptyClipboard() };
            let h = unsafe { GlobalAlloc(2, wide.len() * 2) };
            let ok = if !h.is_null() {
                let dst = unsafe { GlobalLock(h) }.cast::<u16>();
                if !dst.is_null() {
                    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len()); GlobalUnlock(h); }
                    if !unsafe { SetClipboardData(13, h) }.is_null() {
                        true
                    } else {
                        unsafe { GlobalFree(h) };
                        false
                    }
                } else {
                    unsafe { GlobalFree(h) };
                    false
                }
            } else { false };
            unsafe { CloseClipboard() };
            ok
        }
        pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
            let state = unsafe { &*self.state };
            if !state.events.is_empty() || !state.file_drops.is_empty() { return true; }
            let ms = timeout_ms.map_or(u32::MAX, |t| t.min(u32::MAX - 1));
            let h = self.wake.raw();
            let count = u32::from(!h.is_null());
            let handles = if count == 0 { null() } else { &h };
            let result = unsafe { MsgWaitForMultipleObjectsEx(count, handles, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            result <= count
        }
        pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
            if unsafe { (*self.state).alive } {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, self.hwnd, 0, 0, 1) } != 0 {
                    unsafe { TranslateMessage(&m); DispatchMessageW(&m); }
                }
            }
            out.append(&mut unsafe { &mut *self.state }.events);
        }
        pub(super) fn poll_file_drops(&mut self, out: &mut Vec<crate::dnd::InboundDropEvent>) {
            out.append(&mut unsafe { &mut *self.state }.file_drops);
        }
        pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
            if !unsafe { (*self.state).alive } { return Err(WindowError::PresentFailed); }
            rgba_to_bgra(rgba, &mut self.bgra);
            let dc = unsafe { GetDC(self.hwnd) };
            if dc.is_null() { return Err(WindowError::PresentFailed); }
            let bmi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let r = unsafe { StretchDIBits(dc, 0, 0, w as i32, h as i32, 0, 0, w as i32, h as i32, self.bgra.as_ptr().cast(), &bmi, 0, 0x00CC_0020) };
            unsafe { ReleaseDC(self.hwnd, dc) };
            if r <= 0 { Err(WindowError::PresentFailed) } else { Ok(()) }
        }
        pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
            let state = unsafe { &mut *self.state };
            state.min_logical = min.map(|(w, h)| ((f64::from(w) / state.scale).ceil() as u32, (f64::from(h) / state.scale).ceil() as u32));
        }
        pub(super) fn resize(&mut self, w: u32, h: u32) {
            let state = unsafe { &*self.state };
            if !state.alive { return; }
            let bounds = outer_bounds(state.style, state.ex_style, dpi_for_window(self.hwnd), w, h);
            unsafe { SetWindowPos(self.hwnd, null_mut(), 0, 0, bounds.right - bounds.left, bounds.bottom - bounds.top, 0x0016); }
        }
        pub(super) fn set_cursor(&mut self, c: NativeCursor) {
            let id: usize = match c {
                NativeCursor::Default => 32512, NativeCursor::Pointer => 32649, NativeCursor::Text => 32513,
                NativeCursor::Grab | NativeCursor::Grabbing | NativeCursor::Move => 32646,
                NativeCursor::EwResize => 32644, NativeCursor::NsResize => 32645,
                NativeCursor::NwseResize => 32642, NativeCursor::NeswResize => 32643,
                NativeCursor::Crosshair => 32515, NativeCursor::NotAllowed => 32648,
            };
            let h = unsafe { LoadCursorW(null_mut(), id as *const u16) };
            if !h.is_null() {
                let st = unsafe { &mut *self.state };
                st.cursor = h;
                if st.tracking_mouse || st.captured_mask != 0 { unsafe { SetCursor(h) }; }
            }
        }
        pub(super) fn destroy(&mut self) {
            unsafe {
                if self.dock_reserved {
                    let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
                    SHAppBarMessage(ABM_REMOVE, &mut abd);
                    self.dock_reserved = false;
                }
                if (*self.state).alive { SetWindowLongPtrW(self.hwnd, -21, 0); DestroyWindow(self.hwnd); }
                drop(Box::from_raw(self.state));
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{NativeCursor, NativeEvent, NativeKey, NativeMods, RawSurfaceHandle, WindowError};
    use objc2::runtime::Bool;
    use crate::dnd::{DropData, InboundDropEvent};
    use std::{cell::RefCell, collections::HashMap};
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex, Once};
    type Ptr = *mut c_void;

    #[repr(C)] #[derive(Copy, Clone)] struct NsPoint { x: f64, y: f64 }
    #[repr(C)] #[derive(Copy, Clone, Default)] struct NsRect { x: f64, y: f64, w: f64, h: f64 }
    #[repr(C)] #[derive(Copy, Clone)] struct NsSize { w: f64, h: f64 }
    #[repr(C)] struct ObjcSuper { receiver: Ptr, class: Ptr }
    #[repr(C)]
    struct CfRunLoopSourceContext {
        version: isize,
        info: Ptr,
        retain: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
        release: Option<unsafe extern "C" fn(Ptr)>,
        copy_description: Option<unsafe extern "C" fn(Ptr) -> Ptr>,
        equal: Option<unsafe extern "C" fn(Ptr, Ptr) -> u8>,
        hash: Option<unsafe extern "C" fn(Ptr) -> usize>,
        schedule: Option<unsafe extern "C" fn(Ptr, Ptr, Ptr)>,
        cancel: Option<unsafe extern "C" fn(Ptr, Ptr, Ptr)>,
        perform: Option<unsafe extern "C" fn(Ptr)>,
    }

    #[link(name = "objc")] #[link(name = "AppKit", kind = "framework")] unsafe extern "C" {
        fn objc_getClass(n: *const c_char) -> Ptr;
        fn objc_allocateClassPair(superclass: Ptr, name: *const c_char, extra: usize) -> Ptr;
        fn objc_registerClassPair(cls: Ptr);
        fn class_addMethod(cls: Ptr, sel: Ptr, imp: Ptr, types: *const c_char) -> i8;
        fn sel_registerName(n: *const c_char) -> Ptr;
        fn objc_msgSend();
        fn objc_msgSendSuper();
        #[cfg(target_arch = "x86_64")]
        fn objc_msgSend_stret();
        fn pthread_main_np() -> i32;
    }
    #[link(name = "CoreGraphics", kind = "framework")] unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> Ptr;
        fn CGColorSpaceRelease(space: Ptr);
        fn CGDataProviderCreateWithData(info: Ptr, data: *const c_void, size: usize, release_data: Option<unsafe extern "C" fn(Ptr, *const c_void, usize)>) -> Ptr;
        fn CGDataProviderRelease(provider: Ptr);
        fn CGImageCreate(width: usize, height: usize, bits_per_component: usize, bits_per_pixel: usize, bytes_per_row: usize, space: Ptr, bitmap_info: u32, provider: Ptr, decode: *const f64, should_interpolate: bool, intent: i32) -> Ptr;
        fn CGImageRelease(image: Ptr);
    }
    #[link(name = "CoreFoundation", kind = "framework")] unsafe extern "C" {
        static kCFRunLoopDefaultMode: Ptr;
        fn CFRunLoopGetCurrent() -> Ptr;
        fn CFRunLoopWakeUp(rl: Ptr);
        fn CFRunLoopSourceCreate(allocator: Ptr, order: isize, context: *mut CfRunLoopSourceContext) -> Ptr;
        fn CFRunLoopSourceSignal(source: Ptr);
        fn CFRunLoopSourceInvalidate(source: Ptr);
        fn CFRunLoopAddSource(rl: Ptr, source: Ptr, mode: Ptr);
        fn CFRunLoopRemoveSource(rl: Ptr, source: Ptr, mode: Ptr);
        fn CFRetain(cf: Ptr) -> Ptr;
        fn CFRelease(cf: Ptr);
        fn CFRunLoopRunInMode(mode: Ptr, seconds: f64, return_after_source_handled: u8) -> i32;
    }
    unsafe extern "C" fn wake_source_perform(_info: Ptr) {}

    #[derive(Debug)]
    struct MacWakeInner { rl: Ptr, source: Ptr }
    unsafe impl Send for MacWakeInner {}

    #[derive(Debug)]
    pub(super) struct MacWake(Mutex<MacWakeInner>);
    impl MacWake {
        fn current() -> Self {
            let rl = unsafe { CFRunLoopGetCurrent() };
            let mut source = null_mut();
            if !rl.is_null() {
                unsafe { CFRetain(rl) };
                let mut ctx = CfRunLoopSourceContext {
                    version: 0, info: null_mut(), retain: None, release: None,
                    copy_description: None, equal: None, hash: None,
                    schedule: None, cancel: None, perform: Some(wake_source_perform),
                };
                source = unsafe { CFRunLoopSourceCreate(null_mut(), 0, &mut ctx) };
                if !source.is_null() {
                    unsafe { CFRunLoopAddSource(rl, source, kCFRunLoopDefaultMode) };
                }
            }
            Self(Mutex::new(MacWakeInner { rl, source }))
        }
        pub(super) fn wake(&self) {
            let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if !g.source.is_null() { unsafe { CFRunLoopSourceSignal(g.source) }; }
            if !g.rl.is_null() { unsafe { CFRunLoopWakeUp(g.rl) }; }
        }
        fn detach(&self) {
            let (rl, source) = {
                let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let pair = (g.rl, g.source);
                g.rl = null_mut();
                g.source = null_mut();
                pair
            };
            if !source.is_null() {
                if !rl.is_null() { unsafe { CFRunLoopRemoveSource(rl, source, kCFRunLoopDefaultMode) }; }
                unsafe { CFRunLoopSourceInvalidate(source); CFRelease(source); }
            }
            if !rl.is_null() { unsafe { CFRelease(rl) }; }
        }
    }
    impl Drop for MacWake {
        fn drop(&mut self) { self.detach(); }
    }
    macro_rules! objc_calls {
        ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)+) => {$(
            unsafe fn $name(receiver: Ptr, selector: Ptr, $($arg: $ty),*) -> $ret {
                // SAFETY: callers provide a selector with this Objective-C ABI signature.
                let send: unsafe extern "C" fn(Ptr, Ptr, $($ty),*) -> $ret =
                    unsafe { std::mem::transmute(objc_msgSend as *const ()) };
                unsafe { send(receiver, selector, $($arg),*) }
            }
        )+};
    }
    objc_calls! {
        m0() -> Ptr; mv() -> (); mp(value: Ptr) -> (); mb(value: Bool) -> (); mu(value: usize) -> (); mi(value: isize) -> ();
        mf(value: f64) -> (); m_real() -> f64; m_short() -> u16; m_index() -> usize; m_bool() -> Bool;
        m_bool_arg(value: Ptr) -> Bool; m_bool_two(first: Ptr, second: Ptr) -> Bool;
        m_cstr(value: *const c_char) -> Ptr; m_obj(value: Ptr) -> Ptr; m_at(index: usize) -> Ptr;
        m_two(first: Ptr, second: Ptr) -> Ptr; m_set_size(size: NsSize) -> ();
        mr(rect: NsRect) -> Ptr; m_set_frame(rect: NsRect, display: Bool) -> (); minit(rect: NsRect, mask: usize, backing: usize, defer: Bool) -> Ptr;
        m_track(rect: NsRect, options: usize, owner: Ptr, info: Ptr) -> Ptr;
        madd(child: Ptr, order: isize) -> (); m_point() -> NsPoint; mc(point: NsPoint, view: Ptr) -> NsPoint;
        point_arg(point: NsPoint) -> NsPoint; cursor_rect(rect: NsRect, cursor: Ptr) -> ();
        frame_cursor(position: usize, directions: usize) -> Ptr;
    }

    // Intel returns NSRect indirectly. arm64 uses its ordinary message entry point.
    unsafe fn rect_message(receiver: Ptr, selector: Ptr) -> NsRect {
        #[cfg(target_arch = "x86_64")]
        {
            let mut out = NsRect::default();
            let send: unsafe extern "C" fn(*mut NsRect, Ptr, Ptr) = unsafe { std::mem::transmute(objc_msgSend_stret as *const ()) };
            unsafe { send(&mut out, receiver, selector) };
            out
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let send: unsafe extern "C" fn(Ptr, Ptr) -> NsRect = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe { send(receiver, selector) }
        }
    }
    struct AppKitEventQueue {
        events: Vec<NativeEvent>, drops: Vec<InboundDropEvent>, scale: f64, dragging: bool, family: usize, cursor: NativeCursor,
        drag_event: super::dnd_outbound::RetainedEventSlot<Ptr>, last_pos: (f32, f32),
        keys: crate::keys::KeyGate,
    }
    fn replace_drag_event(q: &mut AppKitEventQueue, ev: Ptr) {
        let next = (!ev.is_null()).then_some(ev);
        q.drag_event.replace(next, |e| unsafe { let _ = m0(e, sel(b"retain\0")); }, |old| unsafe { mv(old, sel(b"release\0")) });
    }
    thread_local! { static VIEWS: RefCell<HashMap<usize, AppKitEventQueue>> = RefCell::default(); }
    fn with_view<T>(view: Ptr, f: impl FnOnce(&mut AppKitEventQueue) -> T) -> Option<T> {
        VIEWS.try_with(|views| views.borrow_mut().get_mut(&(view as usize)).map(f)).ok().flatten()
    }
    fn push_view_event(view: Ptr, ev: NativeEvent) { with_view(view, |q| q.events.push(ev)); }
    fn view_scale(view: Ptr) -> f64 { with_view(view, |q| q.scale).unwrap_or(1.0) }
    fn class(name: &CStr) -> Ptr { unsafe { objc_getClass(name.as_ptr()) } }
    unsafe fn ns_string(text: &CStr) -> Ptr { unsafe { m_cstr(class(c"NSString"), sel(b"stringWithUTF8String:\0"), text.as_ptr()) } }
    fn ns_mods(ev: Ptr) -> NativeMods {
        let f = unsafe { m_index(ev, sel(b"modifierFlags\0")) };
        NativeMods { shift: (f & (1 << 17)) != 0, ctrl: (f & (1 << 18)) != 0, alt: (f & (1 << 19)) != 0, meta: (f & (1 << 20)) != 0 }
    }
    fn ns_point_phys(view: Ptr, event: Ptr, selector: &[u8]) -> (f32, f32) {
        let pt = unsafe { mc(view, sel(b"convertPoint:fromView:\0"), m_point(event, sel(selector)), null_mut()) };
        let scale = view_scale(view);
        ((pt.x * scale) as f32, (pt.y * scale) as f32)
    }
    fn ns_key(code: u16, text: &str) -> NativeKey {
        match code {
            36 | 76 => NativeKey::Enter, 53 => NativeKey::Escape, 51 => NativeKey::Backspace, 117 => NativeKey::Delete, 48 => NativeKey::Tab,
            123 => NativeKey::Left, 124 => NativeKey::Right, 126 => NativeKey::Up, 125 => NativeKey::Down,
            115 => NativeKey::Home, 119 => NativeKey::End, 116 => NativeKey::PageUp, 121 => NativeKey::PageDown, 49 => NativeKey::Space,
            _ => text.chars().next().map_or(NativeKey::Unknown(u32::from(code)), NativeKey::Char),
        }
    }
    fn ns_event_chars(ev: Ptr) -> String {
        unsafe {
            let ns = m0(ev, sel(b"characters\0"));
            if ns.is_null() { return String::new(); }
            let utf8: *const c_char = m0(ns, sel(b"UTF8String\0")).cast();
            if utf8.is_null() { String::new() } else { CStr::from_ptr(utf8).to_string_lossy().chars().filter(|c| !c.is_control()).collect() }
        }
    }
    unsafe extern "C" fn yes_imp(_self: Ptr, _cmd: Ptr) -> Bool { Bool::YES }
    unsafe extern "C" fn mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) {
        let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
        let mods = ns_mods(ev);
        with_view(v, |q| { replace_drag_event(q, ev); q.last_pos = (x, y); q.events.push(NativeEvent::PointerDown(1, x, y, mods)); });
    }
    unsafe extern "C" fn mouse_dragged_imp(v: Ptr, _: Ptr, ev: Ptr) {
        let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
        let mods = ns_mods(ev);
        with_view(v, |q| { replace_drag_event(q, ev); q.last_pos = (x, y); q.events.push(NativeEvent::PointerMove(x, y, mods)); });
    }
    unsafe extern "C" fn mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) {
        let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
        let mods = ns_mods(ev);
        with_view(v, |q| { replace_drag_event(q, null_mut()); q.last_pos = (x, y); q.events.push(NativeEvent::PointerUp(1, x, y, mods)); });
    }
    unsafe extern "C" fn right_mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) { let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerDown(3, x, y, ns_mods(ev))); }
    unsafe extern "C" fn right_mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) { let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerUp(3, x, y, ns_mods(ev))); }
    unsafe extern "C" fn other_mouse_down_imp(v: Ptr, _: Ptr, ev: Ptr) { let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerDown(2, x, y, ns_mods(ev))); }
    unsafe extern "C" fn other_mouse_up_imp(v: Ptr, _: Ptr, ev: Ptr) { let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0"); push_view_event(v, NativeEvent::PointerUp(2, x, y, ns_mods(ev))); }
    unsafe extern "C" fn mouse_moved_imp(v: Ptr, _: Ptr, ev: Ptr) {
        let (x, y) = ns_point_phys(v, ev, b"locationInWindow\0");
        let mods = ns_mods(ev);
        with_view(v, |q| { q.last_pos = (x, y); q.events.push(NativeEvent::PointerMove(x, y, mods)); });
    }
    unsafe extern "C" fn scroll_wheel_imp(v: Ptr, _: Ptr, ev: Ptr) {
        unsafe {
            let unit = if m_bool(ev, sel(b"hasPreciseScrollingDeltas\0")).as_bool() { 10.0 } else { 1.0 };
            let x = -m_real(ev, sel(b"scrollingDeltaX\0")) as f32 / unit;
            let y = m_real(ev, sel(b"scrollingDeltaY\0")) as f32 / unit;
            push_view_event(v, NativeEvent::Wheel(x, y, ns_mods(ev)));
        }
    }
    unsafe extern "C" fn set_frame_size(v: Ptr, cmd: Ptr, size: NsSize) {
        unsafe {
            let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
            let send: unsafe extern "C" fn(*const ObjcSuper, Ptr, NsSize) = std::mem::transmute(objc_msgSendSuper as *const ());
            send(&sup, cmd, size);
        }
        let s = view_scale(v);
        push_view_event(v, NativeEvent::Resize((size.w * s).round() as u32, (size.h * s).round() as u32));
    }
    unsafe extern "C" fn backing_changed(v: Ptr, cmd: Ptr) {
        unsafe {
            let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
            let send: unsafe extern "C" fn(*const ObjcSuper, Ptr) = std::mem::transmute(objc_msgSendSuper as *const ());
            send(&sup, cmd);
        }
        let scale = query_scale(v);
        let changed = with_view(v, |q| {
            if q.scale == scale { return false; }
            q.scale = scale;
            q.events.push(NativeEvent::ScaleChanged(scale));
            true
        }).unwrap_or(false);
        if changed {
            unsafe {
                mf(m0(v, sel(b"layer\0")), sel(b"setContentsScale:\0"), scale);
                let r = rect_message(v, sel(b"bounds\0"));
                push_view_event(v, NativeEvent::Resize((r.w * scale).round() as u32, (r.h * scale).round() as u32));
            }
        }
    }
    unsafe fn appkit_cursor(cursor: NativeCursor) -> Ptr {
        let name: &[u8] = match cursor {
            NativeCursor::Default | NativeCursor::Move => b"arrowCursor\0",
            NativeCursor::Pointer => b"pointingHandCursor\0", NativeCursor::Text => b"IBeamCursor\0",
            NativeCursor::Grab => b"openHandCursor\0", NativeCursor::Grabbing => b"closedHandCursor\0",
            NativeCursor::EwResize => b"resizeLeftRightCursor\0", NativeCursor::NsResize => b"resizeUpDownCursor\0",
            NativeCursor::NwseResize | NativeCursor::NeswResize | NativeCursor::Crosshair => b"crosshairCursor\0",
            NativeCursor::NotAllowed => b"operationNotAllowedCursor\0",
        };
        unsafe {
            let cls = class(c"NSCursor");
            let diagonal = sel(b"frameResizeCursorFromPosition:inDirections:\0");
            // The diagonal cursors are available on macOS 15 and newer.
            if matches!(cursor, NativeCursor::NwseResize | NativeCursor::NeswResize)
                && m_bool_arg(cls, sel(b"respondsToSelector:\0"), diagonal).as_bool()
            {
                let top = if cursor == NativeCursor::NwseResize { 1 | 2 } else { 1 | 8 };
                return frame_cursor(cls, diagonal, top, 3);
            }
            m0(cls, sel(name))
        }
    }
    unsafe extern "C" fn reset_cursor_rects(view: Ptr, _: Ptr) {
        let Some(cursor) = with_view(view, |q| q.cursor) else { return; };
        unsafe {
            let cur = appkit_cursor(cursor);
            if !cur.is_null() { cursor_rect(view, sel(b"addCursorRect:cursor:\0"), rect_message(view, sel(b"bounds\0")), cur); }
        }
    }
    unsafe extern "C" fn mouse_entered(v: Ptr, _: Ptr, ev: Ptr) {
        push_view_event(v, NativeEvent::PointerEnter);
        unsafe { mouse_moved_imp(v, null_mut(), ev) };
    }
    unsafe extern "C" fn mouse_exited(v: Ptr, _: Ptr, _: Ptr) { push_view_event(v, NativeEvent::PointerLeave); }
    unsafe extern "C" fn gain_focus(v: Ptr, _: Ptr) -> Bool { push_view_event(v, NativeEvent::FocusChanged(true)); Bool::YES }
    unsafe extern "C" fn lose_focus(v: Ptr, _: Ptr) -> Bool { push_view_event(v, NativeEvent::FocusChanged(false)); Bool::YES }
    unsafe extern "C" fn request_close(v: Ptr, _: Ptr, _: Ptr) -> Bool { push_view_event(v, NativeEvent::CloseRequested); Bool::NO }
    fn file_paths(drag: Ptr) -> Vec<String> {
        unsafe {
            let pb = m0(drag, sel(b"draggingPasteboard\0"));
            let classes = m_obj(class(c"NSArray"), sel(b"arrayWithObject:\0"), class(c"NSURL"));
            let urls = m_two(pb, sel(b"readObjectsForClasses:options:\0"), classes, null_mut());
            (0..m_index(urls, sel(b"count\0"))).filter_map(|i| {
                let url = m_at(urls, sel(b"objectAtIndex:\0"), i);
                if !m_bool(url, sel(b"isFileURL\0")).as_bool() { return None; }
                let resolved = m0(url, sel(b"filePathURL\0"));
                let utf8 = m0(m0(if resolved.is_null() { url } else { resolved }, sel(b"path\0")), sel(b"UTF8String\0")).cast::<c_char>();
                (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
            }).collect()
        }
    }
    unsafe extern "C" fn drag_entered(v: Ptr, _: Ptr, drag: Ptr) -> usize {
        if unsafe { m_index(drag, sel(b"draggingSourceOperationMask\0")) } & 1 == 0 { return 0; }
        let paths = file_paths(drag);
        with_view(v, |q| {
            q.dragging = !paths.is_empty();
            if q.dragging { q.drops.push(InboundDropEvent::Enter(DropData::Files(paths))); }
        });
        unsafe { drag_updated(v, null_mut(), drag) }
    }
    unsafe extern "C" fn drag_updated(v: Ptr, _: Ptr, drag: Ptr) -> usize {
        let copy = unsafe { m_index(drag, sel(b"draggingSourceOperationMask\0")) } & 1;
        if copy == 0 { return 0; }
        let (x, y) = ns_point_phys(v, drag, b"draggingLocation\0");
        with_view(v, |q| {
            if !q.dragging { return 0; }
            q.drops.push(InboundDropEvent::Hover { x, y });
            copy
        }).unwrap_or(0)
    }
    unsafe extern "C" fn drag_exited(v: Ptr, _: Ptr, _: Ptr) {
        with_view(v, |q| if std::mem::take(&mut q.dragging) { q.drops.push(InboundDropEvent::Leave); });
    }
    unsafe extern "C" fn drag_performed(v: Ptr, _: Ptr, drag: Ptr) -> Bool {
        let paths = file_paths(drag);
        Bool::new(with_view(v, |q| {
            q.dragging = false;
            let valid = !paths.is_empty();
            q.drops.push(if valid { InboundDropEvent::Drop(DropData::Files(paths)) } else { InboundDropEvent::Leave });
            valid
        }).unwrap_or(false))
    }
    /// Whether the editor keeps a key; one it does not keep goes up the responder chain to the host.
    unsafe fn admit_key(v: Ptr, cmd: Ptr, ev: Ptr, pressed: bool) -> Option<(NativeKey, String, NativeMods)> {
        let (code, text) = (unsafe { m_short(ev, sel(b"keyCode\0")) }, ns_event_chars(ev));
        let (key, mods) = (ns_key(code, &text), ns_mods(ev));
        if with_view(v, |q| q.keys.admit(key, &text, mods, pressed)).unwrap_or(true) { return Some((key, text, mods)); }
        push_view_event(v, NativeEvent::KeyPassed { key, mods, pressed, xkb: None });
        unsafe {
            let sup = ObjcSuper { receiver: v, class: class(c"NSView") };
            let send: unsafe extern "C" fn(*const ObjcSuper, Ptr, Ptr) = std::mem::transmute(objc_msgSendSuper as *const ());
            send(&sup, cmd, ev);
        }
        None
    }
    unsafe extern "C" fn key_down_imp(v: Ptr, cmd: Ptr, ev: Ptr) {
        if let Some((key, text, mods)) = unsafe { admit_key(v, cmd, ev, true) } { push_view_event(v, NativeEvent::KeyDown { key, text, mods }); }
    }
    unsafe extern "C" fn key_up_imp(v: Ptr, cmd: Ptr, ev: Ptr) {
        if let Some((key, _, mods)) = unsafe { admit_key(v, cmd, ev, false) } { push_view_event(v, NativeEvent::KeyUp { key, mods }); }
    }
    unsafe extern "C" fn release_rgba_box(_: Ptr, data: *const c_void, size: usize) {
        if !data.is_null() { unsafe { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(data as *mut u8, size))); } }
    }
    fn sel(name: &[u8]) -> Ptr { unsafe { sel_registerName(name.as_ptr().cast()) } }
    fn ensure_view_class() -> Ptr {
        let cls_name = format!("MorfNativeView_{:x}\0", yes_imp as *const () as usize);
        static REG: Once = Once::new();
        REG.call_once(|| unsafe {
            if objc_getClass(cls_name.as_ptr().cast()).is_null() {
                let sup = objc_getClass(c"NSView".as_ptr());
                let cls = if sup.is_null() { null_mut() } else { objc_allocateClassPair(sup, cls_name.as_ptr().cast(), 0) };
                if !cls.is_null() {
                    #[cfg(target_arch = "aarch64")] let boolean = (c"B@:", c"B@:@");
                    #[cfg(target_arch = "x86_64")] let boolean = (c"c@:", c"c@:@");
                    let (ev_ty, bool_ty) = (c"v@:@", boolean.0);
                    for (s, imp, ty) in [
                        (b"acceptsFirstResponder\0".as_slice(), yes_imp as *const () as Ptr, bool_ty), (b"isFlipped\0", yes_imp as *const () as Ptr, bool_ty),
                        (b"mouseDown:\0", mouse_down_imp as *const () as Ptr, ev_ty), (b"mouseUp:\0", mouse_up_imp as *const () as Ptr, ev_ty),
                        (b"rightMouseDown:\0", right_mouse_down_imp as *const () as Ptr, ev_ty), (b"rightMouseUp:\0", right_mouse_up_imp as *const () as Ptr, ev_ty),
                        (b"otherMouseDown:\0", other_mouse_down_imp as *const () as Ptr, ev_ty), (b"otherMouseUp:\0", other_mouse_up_imp as *const () as Ptr, ev_ty),
                        (b"mouseMoved:\0", mouse_moved_imp as *const () as Ptr, ev_ty), (b"mouseDragged:\0", mouse_dragged_imp as *const () as Ptr, ev_ty),
                        (b"rightMouseDragged:\0", mouse_moved_imp as *const () as Ptr, ev_ty), (b"otherMouseDragged:\0", mouse_moved_imp as *const () as Ptr, ev_ty),
                        (b"scrollWheel:\0", scroll_wheel_imp as *const () as Ptr, ev_ty), (b"keyDown:\0", key_down_imp as *const () as Ptr, ev_ty), (b"keyUp:\0", key_up_imp as *const () as Ptr, ev_ty),
                        (b"setFrameSize:\0", set_frame_size as *const () as Ptr, c"v@:{CGSize=dd}"),
                        (b"viewDidChangeBackingProperties\0", backing_changed as *const () as Ptr, c"v@:"),
                        (b"becomeFirstResponder\0", gain_focus as *const () as Ptr, bool_ty),
                        (b"resignFirstResponder\0", lose_focus as *const () as Ptr, bool_ty),
                        (b"resetCursorRects\0", reset_cursor_rects as *const () as Ptr, c"v@:"),
                        (b"mouseEntered:\0", mouse_entered as *const () as Ptr, ev_ty),
                        (b"mouseExited:\0", mouse_exited as *const () as Ptr, ev_ty),
                        (b"windowShouldClose:\0", request_close as *const () as Ptr, boolean.1),
                        (b"draggingEntered:\0", drag_entered as *const () as Ptr, c"Q@:@"),
                        (b"draggingUpdated:\0", drag_updated as *const () as Ptr, c"Q@:@"),
                        (b"draggingExited:\0", drag_exited as *const () as Ptr, ev_ty),
                        (b"performDragOperation:\0", drag_performed as *const () as Ptr, boolean.1),
                    ] { class_addMethod(cls, sel(s), imp, ty.as_ptr()); }
                    objc_registerClassPair(cls);
                }
            }
        });
        unsafe { objc_getClass(cls_name.as_ptr().cast()) }
    }
    fn query_scale(view_or_parent: Ptr) -> f64 {
        unsafe {
            let win = m0(view_or_parent, sel(b"window\0"));
            let s = if !win.is_null() { m_real(win, sel(b"backingScaleFactor\0")) } else {
                let scr_cls = objc_getClass(c"NSScreen".as_ptr());
                let main = if scr_cls.is_null() { null_mut() } else { m0(scr_cls, sel(b"mainScreen\0")) };
                if main.is_null() { 1.0 } else { m_real(main, sel(b"backingScaleFactor\0")) }
            };
            if s.is_finite() && s > 0.0 { s.clamp(1.0, 4.0) } else { 1.0 }
        }
    }
    unsafe fn setup_view(view: Ptr, scale: f64, family: usize) {
        VIEWS.with_borrow_mut(|views| views.insert(view as usize, AppKitEventQueue {
            events: Vec::new(), drops: Vec::new(), scale, dragging: false, family, cursor: NativeCursor::Default,
            drag_event: super::dnd_outbound::RetainedEventSlot::new(), last_pos: (0.0, 0.0),
            keys: crate::keys::KeyGate::default(),
        }));
        unsafe {
            mu(view, sel(b"setAutoresizingMask:\0"), 2 | 16);
            mb(view, sel(b"setWantsLayer:\0"), Bool::YES);
            mf(m0(view, sel(b"layer\0")), sel(b"setContentsScale:\0"), scale);
            let types = m_obj(class(c"NSArray"), sel(b"arrayWithObject:\0"), ns_string(c"public.file-url"));
            mp(view, sel(b"registerForDraggedTypes:\0"), types);
            // Mouse events, always active, constrained to the view's visible rectangle.
            let area = m_track(m0(class(c"NSTrackingArea"), sel(b"alloc\0")),
                sel(b"initWithRect:options:owner:userInfo:\0"), NsRect::default(), 0x283, view, null_mut());
            if !area.is_null() { mp(view, sel(b"addTrackingArea:\0"), area); mv(area, sel(b"release\0")); }
        }
    }

    unsafe fn find_screen(output: Option<&str>) -> Ptr {
        let cls = unsafe { objc_getClass(c"NSScreen".as_ptr()) };
        if cls.is_null() { return null_mut(); }
        if let Some(want) = output {
            let screens = unsafe { m0(cls, sel(b"screens\0")) };
            if !screens.is_null() {
                let count = unsafe { m_index(screens, sel(b"count\0")) };
                for i in 0..count {
                    let scr = unsafe { m_at(screens, sel(b"objectAtIndex:\0"), i) };
                    if scr.is_null() { continue; }
                    let name = unsafe { m0(scr, sel(b"localizedName\0")) };
                    if !name.is_null() {
                        let utf8: *const c_char = unsafe { m0(name, sel(b"UTF8String\0")) }.cast();
                        if !utf8.is_null() && unsafe { CStr::from_ptr(utf8) }.to_str().ok() == Some(want) {
                            return scr;
                        }
                    }
                }
            }
        }
        unsafe { m0(cls, sel(b"mainScreen\0")) }
    }

    #[derive(Debug)]
    pub(super) struct AppKitWindow { view: Ptr, parent: Ptr, panel: Ptr, family: usize, wake: Arc<MacWake>, dock_options: Option<crate::shell::DockOptions>, granted_backdrop: crate::Backdrop, effect_view: Ptr }
    impl AppKitWindow {
        pub(super) fn open_with_options(parent: usize, w: u32, h: u32, title: &str, options: &super::WindowOpenOptions) -> Result<Self, WindowError> {
            if unsafe { pthread_main_np() } == 0 { return Err(WindowError::WindowCreateFailed); }
            if parent == 0 && let Some(opts) = &options.dock {
                let clamped = crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
                unsafe {
                    let win_cls = objc_getClass(c"NSWindow".as_ptr());
                    let view_cls = ensure_view_class();
                    if win_cls.is_null() || view_cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
                    let scr = find_screen(clamped.output.as_deref());
                    let vf = if !scr.is_null() { rect_message(scr, sel(b"visibleFrame\0")) } else { NsRect { x: 0.0, y: 0.0, w: f64::from(w), h: f64::from(h) } };
                    let (fx, fy, fw, fh) = super::dock::macos_dock_frame(clamped.edge, clamped.thickness_px, (vf.x, vf.y, vf.w, vf.h));
                    let win = minit(m0(win_cls, sel(b"alloc\0")), sel(b"initWithContentRect:styleMask:backing:defer:\0"), NsRect { x: fx, y: fy, w: fw, h: fh }, 0, 2, Bool::NO);
                    if win.is_null() { return Err(WindowError::WindowCreateFailed); }
                    let scale = if !scr.is_null() { m_real(scr, sel(b"backingScaleFactor\0")).max(1.0) } else { 1.0 };
                    let view = mr(m0(view_cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: fw, h: fh });
                    if view.is_null() { mv(win, sel(b"release\0")); return Err(WindowError::WindowCreateFailed); }
                    setup_view(view, scale, view as usize);
                    mi(win, sel(b"setLevel:\0"), 3);
                    mu(win, sel(b"setCollectionBehavior:\0"), 1);
                    mb(win, sel(b"setReleasedWhenClosed:\0"), Bool::NO);
                    mp(win, sel(b"setDelegate:\0"), view);
                    mp(win, sel(b"setContentView:\0"), view);
                    let mut docked = Self { view, parent: null_mut(), panel: win, family: view as usize, wake: Arc::new(MacWake::current()), dock_options: Some(clamped), granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() };
                    let _ = docked.set_backdrop(options.backdrop);
                    docked.set_title(title);
                    docked.set_visible(true);
                    return Ok(docked);
                }
            }
            if parent == 0 { return Err(WindowError::WindowCreateFailed); }
            unsafe {
                let cls = ensure_view_class();
                if cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
                let scale = query_scale(parent as Ptr);
                let view = mr(m0(cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: f64::from(w) / scale, h: f64::from(h) / scale });
                if view.is_null() { return Err(WindowError::WindowCreateFailed); }
                setup_view(view, scale, view as usize);
                mp(parent as Ptr, sel(b"addSubview:\0"), view);
                Ok(Self { view, parent: parent as Ptr, panel: null_mut(), family: view as usize, wake: Arc::new(MacWake::current()), dock_options: None, granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() })
            }
        }
        pub(super) fn granted_backdrop(&self) -> crate::Backdrop { self.granted_backdrop }
        pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
            if self.panel.is_null() { self.granted_backdrop = crate::Backdrop::Opaque; return crate::Backdrop::Opaque; }
            let mut granted = crate::Backdrop::grant(requested, self.window_caps());
            unsafe {
                if !self.effect_view.is_null() {
                    mv(self.view, sel(b"removeFromSuperview\0"));
                    mp(self.panel, sel(b"setContentView:\0"), self.view);
                    self.effect_view = null_mut();
                }
                if granted == crate::Backdrop::Opaque {
                    mb(self.panel, sel(b"setOpaque:\0"), Bool::YES);
                    mp(self.panel, sel(b"setBackgroundColor:\0"), m0(class(c"NSColor"), sel(b"windowBackgroundColor\0")));
                } else {
                    mb(self.panel, sel(b"setOpaque:\0"), Bool::NO);
                    mp(self.panel, sel(b"setBackgroundColor:\0"), m0(class(c"NSColor"), sel(b"clearColor\0")));
                    if granted == crate::Backdrop::Frosted {
                        let bounds = rect_message(self.view, sel(b"bounds\0"));
                        let vev = mr(m0(class(c"NSVisualEffectView"), sel(b"alloc\0")), sel(b"initWithFrame:\0"), bounds);
                        if vev.is_null() { granted = crate::Backdrop::Translucent; } else {
                            mu(vev, sel(b"setBlendingMode:\0"), 0);
                            mu(vev, sel(b"setState:\0"), 1);
                            mu(vev, sel(b"setAutoresizingMask:\0"), 18);
                            mu(self.view, sel(b"setAutoresizingMask:\0"), 18);
                            mv(self.view, sel(b"removeFromSuperview\0"));
                            mp(self.panel, sel(b"setContentView:\0"), vev);
                            mp(vev, sel(b"addSubview:\0"), self.view);
                            mv(vev, sel(b"release\0"));
                            self.effect_view = vev;
                        }
                    }
                }
            }
            self.granted_backdrop = granted;
            granted
        }
        pub(super) fn is_dock_reserved(&self) -> bool { false }
        pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> { self.dock_options.as_ref().map(|d| d.edge) }
        pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
            if self.panel.is_null() { return None; }
            let opts = self.dock_options.as_mut()?;
            opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
            unsafe {
                let scr = { let s = m0(self.panel, sel(b"screen\0")); if s.is_null() { find_screen(opts.output.as_deref()) } else { s } };
                if scr.is_null() { return None; }
                let vf = rect_message(scr, sel(b"visibleFrame\0"));
                let (fx, fy, fw, fh) = super::dock::macos_dock_frame(opts.edge, opts.thickness_px, (vf.x, vf.y, vf.w, vf.h));
                m_set_frame(self.panel, sel(b"setFrame:display:\0"), NsRect { x: fx, y: fy, w: fw, h: fh }, Bool::YES);
                m_set_size(self.view, sel(b"setFrameSize:\0"), NsSize { w: fw, h: fh });
                let s = self.scale_factor();
                Some(((fw * s).round().max(1.0) as u32, (fh * s).round().max(1.0) as u32))
            }
        }
        pub(super) fn wake(&self) -> Arc<MacWake> { Arc::clone(&self.wake) }
        pub(super) fn scale_factor(&self) -> f64 { view_scale(self.view) }
        pub(super) fn initial_size(&self) -> (u32, u32) {
            let r = unsafe { rect_message(self.view, sel(b"bounds\0")) };
            let s = self.scale_factor();
            ((r.w * s).round() as u32, (r.h * s).round() as u32)
        }
        pub(super) fn set_title(&mut self, title: &str) {
            if self.panel.is_null() { return; }
            let Ok(cstr) = std::ffi::CString::new(title) else { return; };
            unsafe {
                let ns_cls = objc_getClass(c"NSString".as_ptr());
                if ns_cls.is_null() { return; }
                let s = ns_string(&cstr);
                if !s.is_null() { mp(self.panel, sel(b"setTitle:\0"), s); }
            }
        }
        pub(super) fn set_visible(&mut self, visible: bool) {
            if self.panel.is_null() { return; }
            unsafe {
                mp(self.panel, sel(if visible { b"orderFront:\0".as_slice() } else { b"orderOut:\0".as_slice() }), null_mut());
            }
        }
        pub(super) fn focus(&mut self) -> bool {
            if self.panel.is_null() { return false; }
            unsafe { mp(self.panel, sel(b"makeKeyAndOrderFront:\0"), null_mut()); }
            true
        }
        pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
            unsafe {
                let win = if !self.panel.is_null() { self.panel } else { m0(self.view, sel(b"window\0")) };
                let scr = if !win.is_null() { m0(win, sel(b"screen\0")) } else { null_mut() };
                let scr = if !scr.is_null() { scr } else {
                    let cls = objc_getClass(c"NSScreen".as_ptr());
                    if cls.is_null() { null_mut() } else { m0(cls, sel(b"mainScreen\0")) }
                };
                if scr.is_null() { return None; }
                let vf = rect_message(scr, sel(b"visibleFrame\0"));
                (vf.w > 0.0 && vf.h > 0.0).then_some((vf.x.round() as i32, vf.y.round() as i32, vf.w.floor().max(1.0) as u32, vf.h.floor().max(1.0) as u32))
            }
        }
        pub(super) fn window_caps(&self) -> crate::WindowCaps {
            crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop: crate::Backdrop::Frosted }
        }
        pub(super) fn open_top_level(&self, req: &crate::WindowRequest) -> Result<(Self, crate::Backdrop), WindowError> {
            let caps = self.window_caps();
            let granted = crate::Backdrop::grant(req.backdrop, caps);
            let wa = self.work_area().unwrap_or((0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1));
            let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
            let editor = unsafe {
                let win = m0(self.view, sel(b"window\0"));
                if win.is_null() { wa } else {
                    let rect = rect_message(self.view, sel(b"bounds\0"));
                    let origin = mc(self.view, sel(b"convertPoint:toView:\0"), NsPoint { x: rect.x, y: rect.y + rect.h }, null_mut());
                    let pt = point_arg(win, sel(b"convertPointToScreen:\0"), origin);
                    (pt.x.round() as i32, pt.y.round() as i32, rect.w.round() as u32, rect.h.round() as u32)
                }
            };
            let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), editor, wa);
            unsafe {
                let panel_cls = objc_getClass(c"NSPanel".as_ptr());
                let view_cls = ensure_view_class();
                if panel_cls.is_null() || view_cls.is_null() { return Err(WindowError::LibraryUnavailable("AppKit")); }
                let mask: usize = 1 | 2 | (1 << 4) | if req.resizable { 8 } else { 0 };
                let rect = NsRect { x: f64::from(lx), y: f64::from(ly), w: f64::from(lw), h: f64::from(lh) };
                let panel = minit(m0(panel_cls, sel(b"alloc\0")), sel(b"initWithContentRect:styleMask:backing:defer:\0"), rect, mask, 2, Bool::NO);
                if panel.is_null() { return Err(WindowError::WindowCreateFailed); }
                let scale = query_scale(self.view);
                let view = mr(m0(view_cls, sel(b"alloc\0")), sel(b"initWithFrame:\0"), NsRect { x: 0.0, y: 0.0, w: f64::from(lw), h: f64::from(lh) });
                if view.is_null() { mv(panel, sel(b"release\0")); return Err(WindowError::WindowCreateFailed); }
                setup_view(view, scale, self.family);
                mb(panel, sel(b"setReleasedWhenClosed:\0"), Bool::NO);
                mp(panel, sel(b"setDelegate:\0"), view);
                m_set_size(panel, sel(b"setContentMinSize:\0"), NsSize { w: f64::from(req.min_size.0.max(1)), h: f64::from(req.min_size.1.max(1)) });
                mp(panel, sel(b"setContentView:\0"), view);
                let parent_win = m0(self.view, sel(b"window\0"));
                if !parent_win.is_null() {
                    madd(parent_win, sel(b"addChildWindow:ordered:\0"), panel, 1);
                }
                let mut child = Self { view, parent: null_mut(), panel, family: self.family, wake: Arc::new(MacWake::current()), dock_options: None, granted_backdrop: crate::Backdrop::Opaque, effect_view: null_mut() };
                let granted = child.set_backdrop(granted);
                child.set_title(&req.title);
                if req.focus { let _ = child.focus(); } else { child.set_visible(true); }
                Ok((child, granted))
            }
        }
        pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
            if self.view.is_null() { None } else { Some(RawSurfaceHandle::Metal { ns_view: self.view as usize }) }
        }
        pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
            let hosted = !self.parent.is_null();
            with_view(self.view, |q| q.keys.set(claims, hosted));
        }
        pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
            unsafe {
                let win = m0(self.view, sel(b"window\0"));
                if !win.is_null() { m_bool_arg(win, sel(b"makeFirstResponder:\0"), if focused { self.view } else { self.parent }); }
            }
        }
        pub(super) fn clipboard_get(&self) -> Option<String> {
            unsafe {
                let (pb_cls, ns_cls) = (objc_getClass(c"NSPasteboard".as_ptr()), objc_getClass(c"NSString".as_ptr()));
                if pb_cls.is_null() || ns_cls.is_null() { return None; }
                let pb = m0(pb_cls, sel(b"generalPasteboard\0"));
                if pb.is_null() { return None; }
                for ty_name in [b"public.utf8-plain-text\0".as_slice(), b"NSStringPboardType\0".as_slice()] {
                    let ty = m_cstr(ns_cls, sel(b"stringWithUTF8String:\0"), ty_name.as_ptr().cast());
                    if ty.is_null() { continue; }
                    let s = m_obj(pb, sel(b"stringForType:\0"), ty);
                    if m_bool_arg(s, sel(b"isKindOfClass:\0"), ns_cls).as_bool() {
                        let utf8: *const c_char = m0(s, sel(b"UTF8String\0")).cast();
                        if !utf8.is_null() {
                            return CStr::from_ptr(utf8).to_str().ok().map(str::to_owned);
                        }
                    }
                }
                None
            }
        }
        pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
            let Ok(cstr) = std::ffi::CString::new(text) else { return false; };
            unsafe {
                let (pb_cls, ns_cls) = (objc_getClass(c"NSPasteboard".as_ptr()), objc_getClass(c"NSString".as_ptr()));
                if pb_cls.is_null() || ns_cls.is_null() { return false; }
                let pb = m0(pb_cls, sel(b"generalPasteboard\0"));
                if pb.is_null() { return false; }
                let ns_str = ns_string(&cstr);
                let ns_ty = ns_string(c"public.utf8-plain-text");
                if ns_str.is_null() || ns_ty.is_null() { return false; }
                let _ = m_index(pb, sel(b"clearContents\0"));
                m_bool_two(pb, sel(b"setString:forType:\0"), ns_str, ns_ty).as_bool()
            }
        }
        pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
            if VIEWS.with_borrow(|views| views.values().any(|q| q.family == self.family && (!q.events.is_empty() || !q.drops.is_empty()))) { return true; }
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, timeout_ms.map_or(1.0e9, |m| f64::from(m) / 1000.0), 1) != 3 }
        }
        pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
            with_view(self.view, |q| out.append(&mut q.events));
        }
        pub(super) fn poll_file_drops(&mut self, out: &mut Vec<InboundDropEvent>) {
            with_view(self.view, |q| out.append(&mut q.drops));
        }
        pub(super) fn present_rgba8(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), WindowError> {
            unsafe {
                let cs = CGColorSpaceCreateDeviceRGB();
                if cs.is_null() { return Err(WindowError::PresentFailed); }
                let owned = rgba.to_vec().into_boxed_slice();
                let (len, raw) = (owned.len(), Box::into_raw(owned) as *mut u8);
                let provider = CGDataProviderCreateWithData(null_mut(), raw.cast(), len, Some(release_rgba_box));
                if provider.is_null() { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(raw, len))); CGColorSpaceRelease(cs); return Err(WindowError::PresentFailed); }
                let cg_image = CGImageCreate(width as usize, height as usize, 8, 32, (width as usize) * 4, cs, 3, provider, null(), false, 0);
                if cg_image.is_null() { CGDataProviderRelease(provider); CGColorSpaceRelease(cs); return Err(WindowError::PresentFailed); }
                let l = m0(self.view, sel(b"layer\0"));
                if !l.is_null() { mp(l, sel(b"setContents:\0"), cg_image); mv(l, sel(b"setNeedsDisplay\0")); }
                CGImageRelease(cg_image); CGDataProviderRelease(provider); CGColorSpaceRelease(cs);
                if l.is_null() { Err(WindowError::PresentFailed) } else { Ok(()) }
            }
        }
        pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
            if self.panel.is_null() { return; }
            let s = self.scale_factor().max(1.0);
            let (w, h) = min.map_or((1.0, 1.0), |(w, h)| ((f64::from(w) / s).ceil().max(1.0), (f64::from(h) / s).ceil().max(1.0)));
            unsafe { m_set_size(self.panel, sel(b"setContentMinSize:\0"), NsSize { w, h }); }
        }
        pub(super) fn resize(&mut self, w: u32, h: u32) {
            let scale = self.scale_factor();
            let size = NsSize { w: f64::from(w) / scale, h: f64::from(h) / scale };
            unsafe {
                if self.panel.is_null() { m_set_size(self.view, sel(b"setFrameSize:\0"), size); }
                else { m_set_size(self.panel, sel(b"setContentSize:\0"), size); }
            }
        }
        pub(super) fn set_cursor(&mut self, cursor: NativeCursor) {
            with_view(self.view, |q| q.cursor = cursor);
            unsafe {
                let window = m0(self.view, sel(b"window\0"));
                mp(window, sel(b"invalidateCursorRectsForView:\0"), self.view);
            }
        }
        pub(super) fn start_outbound_drag(
            &mut self,
            proxy: &super::dnd_outbound::RawHandleProxy,
            ticket: matari_audio_drag_and_drop::StartTicket,
        ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
            use super::dnd_outbound::OutboundStartErr;
            let ev = with_view(self.view, |q| {
                q.drag_event.take_or_fallback(
                    || {
                        let app = unsafe { m0(class(c"NSApplication"), sel(b"sharedApplication\0")) };
                        let cur = if app.is_null() { null_mut() } else { unsafe { m0(app, sel(b"currentEvent\0")) } };
                        (!cur.is_null()).then_some(cur)
                    },
                    |e| unsafe { let _ = m0(e, sel(b"retain\0")); },
                )
            }).flatten();
            let Some(ev) = ev else {
                return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other("AppKit outbound drag missing initiating NSEvent"))));
            };
            let origin = match unsafe { matari_audio_drag_and_drop::DragOrigin::with_appkit_event(proxy, std::ptr::NonNull::new_unchecked(ev)) } {
                Ok(origin) => origin,
                Err(err) => {
                    unsafe { mv(ev, sel(b"release\0")) };
                    return Err(OutboundStartErr::Rejected(ticket.reject(std::io::Error::other(format!("{err:?}")))));
                }
            };
            let result = ticket.start(&mut matari_audio_drag_and_drop::NativeRuntime, origin);
            unsafe { mv(ev, sel(b"release\0")) };
            with_view(self.view, |q| {
                replace_drag_event(q, null_mut());
                let (lx, ly) = q.last_pos;
                q.events.extend([NativeEvent::PointerUp(1, lx, ly, NativeMods::default()), NativeEvent::PointerLeave]);
            });
            self.wake.wake();
            result.map_err(|err| OutboundStartErr::Failed(format!("{err:?}")))
        }
        pub(super) fn destroy(&mut self) {
            self.wake.detach();
            let _ = VIEWS.try_with(|views| {
                if let Some(mut q) = views.borrow_mut().remove(&(self.view as usize)) {
                    replace_drag_event(&mut q, null_mut());
                }
            });
            unsafe {
                if !self.panel.is_null() {
                    let pwin = m0(self.panel, sel(b"parentWindow\0"));
                    if !pwin.is_null() { mp(pwin, sel(b"removeChildWindow:\0"), self.panel); }
                    mp(self.panel, sel(b"setDelegate:\0"), null_mut()); mv(self.panel, sel(b"close\0")); mv(self.panel, sel(b"release\0"));
                }
                mv(self.view, sel(b"removeFromSuperview\0")); mv(self.view, sel(b"release\0"));
            }
        }
    }
}

#[derive(Debug)]
struct HeadlessState {
    pixels: Vec<u8>, wake: Arc<AtomicBool>, clipboard: Option<String>, queued: Vec<NativeEvent>,
    file_drops: Vec<crate::dnd::InboundDropEvent>, outbound_drags: Vec<(Vec<std::path::PathBuf>, Option<crate::dnd::DragPreview>)>,
    work_area: Option<(i32, i32, u32, u32)>, caps: crate::WindowCaps, title: String, visible: bool, focused: bool,
    backdrop: crate::Backdrop, last_stamp: (u32, u32), scale: f64,
    dock: Option<crate::shell::DockOptions>, dock_reserved: bool, dock_work_area: (i32, i32, u32, u32),
}

impl HeadlessState {
    fn new(w: u32, h: u32, title: &str, backdrop: crate::Backdrop, focus: bool, work_area: Option<(i32, i32, u32, u32)>, caps: crate::WindowCaps) -> Self {
        Self {
            pixels: vec![0; (w as usize).saturating_mul(h as usize).saturating_mul(4)],
            wake: Arc::new(AtomicBool::new(false)), clipboard: None, queued: Vec::new(), file_drops: Vec::new(), outbound_drags: Vec::new(),
            work_area, caps, title: title.to_owned(), visible: true, focused: focus, backdrop, last_stamp: (0, 0), scale: 1.0,
            dock: None, dock_reserved: false, dock_work_area: work_area.unwrap_or((0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1)),
        }
    }
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum Backend {
    Headless(Box<HeadlessState>),
    #[cfg(target_os = "linux")] X11(linux::X11Window),
    #[cfg(target_os = "linux")] Wayland(linux::WaylandWindow),
    #[cfg(target_os = "windows")] Win32(win32::Win32Window),
    #[cfg(target_os = "macos")] AppKit(macos::AppKitWindow),
}

pub struct NativeWindow {
    width: u32, height: u32, min_size: Option<(u32, u32)>, cursor: NativeCursor, backend: Backend,
    #[cfg(not(target_arch = "wasm32"))] dnd_ctrl: matari_audio_drag_and_drop::Controller, dnd_pending: Vec<NativeEvent>,
}
impl fmt::Debug for NativeWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeWindow").field("width", &self.width).field("height", &self.height).field("backend", &self.backend).finish()
    }
}

impl NativeWindow {
    fn wrap(width: u32, height: u32, backend: Backend) -> Self {
        Self {
            width, height, min_size: None, cursor: NativeCursor::Default, backend,
            #[cfg(not(target_arch = "wasm32"))] dnd_ctrl: matari_audio_drag_and_drop::Controller::new(), dnd_pending: Vec::new(),
        }
    }
    pub fn open(parent: ParentWindow, width: u32, height: u32, title: &str) -> Result<Self, WindowError> {
        Self::open_with_options(parent, width, height, title, WindowOpenOptions::default())
    }
    pub fn open_with_options(parent: ParentWindow, width: u32, height: u32, title: &str, options: WindowOpenOptions) -> Result<Self, WindowError> {
        if width == 0 || height == 0 { return Err(WindowError::InvalidDimensions); }
        let (width, height, backend) = match parent {
            ParentWindow::Headless => {
                let (dw, dh, dock_clamped, dock_reserved, dock_wa) = if let Some(opts) = options.dock {
                    let clamped = crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output);
                    let wa = (0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1);
                    let (dw, dh) = dock::headless_dock_size(clamped.edge, clamped.thickness_px, wa);
                    (dw, dh, Some(clamped), true, wa)
                } else {
                    (width, height, None, false, (0, 0, crate::FALLBACK_WORK_AREA.0, crate::FALLBACK_WORK_AREA.1))
                };
                let caps = crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop: crate::Backdrop::Frosted };
                let mut st = HeadlessState::new(dw, dh, title, crate::Backdrop::grant(options.backdrop, caps), true, None, caps);
                (st.dock, st.dock_reserved, st.dock_work_area) = (dock_clamped, dock_reserved, dock_wa);
                (dw, dh, Backend::Headless(Box::new(st)))
            }
            #[cfg(target_os = "linux")] ParentWindow::X11(xid) => { let mut win = linux::X11Window::open_with_options(xid, width, height, &options)?; if xid == 0 { win.set_title(title); } let (iw, ih) = win.initial_size(); (iw, ih, Backend::X11(win)) }
            #[cfg(target_os = "linux")] ParentWindow::Wayland(surf) => { let win = linux::WaylandWindow::open_with_options(None, surf, width, height, title, &options)?; let (iw, ih) = win.initial_size(); (iw, ih, Backend::Wayland(win)) }
            #[cfg(target_os = "linux")] ParentWindow::WaylandOnDisplay { display, surface } => { let win = linux::WaylandWindow::open_with_options(Some(display), surface, width, height, title, &options)?; let (iw, ih) = win.initial_size(); (iw, ih, Backend::Wayland(win)) }
            #[cfg(target_os = "linux")] ParentWindow::WaylandNested { socket, token } => return Self::open_nested_token(socket, token, width, height, title),
            #[cfg(target_os = "windows")] ParentWindow::Win32(hwnd) => { let win = win32::Win32Window::open_with_options(hwnd, width, height, title, &options)?; let (iw, ih) = if options.dock.is_some() { win.initial_size() } else { (width, height) }; (iw, ih, Backend::Win32(win)) }
            #[cfg(target_os = "macos")] ParentWindow::AppKit(view) => { let win = macos::AppKitWindow::open_with_options(view, width, height, title, &options)?; let (iw, ih) = if options.dock.is_some() { win.initial_size() } else { (width, height) }; (iw, ih, Backend::AppKit(win)) }
            _ => return Err(WindowError::LibraryUnavailable("unsupported_parent_for_os")),
        };
        Ok(Self::wrap(width, height, backend))
    }
    /// Opens a CLAP nested Wayland embedded window (`clap_surface_embedding_v1`), taking ownership of `socket`.
    #[allow(unused_variables)]
    pub fn open_wayland_nested(socket: i32, token: &str, width: u32, height: u32, title: &str) -> Result<Self, WindowError> {
        if width == 0 || height == 0 { return Err(WindowError::InvalidDimensions); }
        #[cfg(target_os = "linux")]
        { Ok(Self::wrap(width, height, Backend::Wayland(linux::WaylandWindow::open_nested(socket, token, width, height, title)?))) }
        #[cfg(not(target_os = "linux"))]
        { Err(WindowError::LibraryUnavailable("wayland_nested")) }
    }
    /// [`ParentWindow::WaylandNested`]: always takes ownership of `socket` (closing it on failure); a null or
    /// non-UTF-8 `token` fails cleanly.
    #[cfg(target_os = "linux")]
    fn open_nested_token(socket: i32, token: usize, width: u32, height: u32, title: &str) -> Result<Self, WindowError> {
        // SAFETY: `ParentWindow::from_wayland_nested` documents `token` as null or a NUL-terminated C string the host keeps alive across `open`.
        let tok = (token != 0).then(|| unsafe { std::ffi::CStr::from_ptr(token as *const std::ffi::c_char) }).and_then(|c| c.to_str().ok());
        if let Some(tok) = tok { return Self::open_wayland_nested(socket, tok, width, height, title); }
        // SAFETY: the window owns `socket`; closing an fd has no memory-safety preconditions.
        if socket >= 0 { unsafe extern "C" { fn close(fd: std::ffi::c_int) -> std::ffi::c_int; } unsafe { close(socket) }; }
        Err(WindowError::WindowCreateFailed)
    }
    /// Probes what plugin top-level windows and backdrops the platform grants under this editor window.
    #[must_use] pub fn window_caps(&self) -> crate::WindowCaps {
        match &self.backend {
            Backend::Headless(h) => h.caps,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.window_caps(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.window_caps(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.window_caps(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.window_caps(),
        }
    }
    /// Configures synthetic [`crate::WindowCaps`] on a headless window for tests.
    #[allow(irrefutable_let_patterns)]
    pub fn set_window_caps(&mut self, caps: crate::WindowCaps) {
        if let Backend::Headless(h) = &mut self.backend { h.caps = caps; h.backdrop = crate::Backdrop::grant(h.backdrop, caps); }
    }
    /// Opens a plugin-owned top-level window parented to `self`, returning the window and granted [`crate::Backdrop`].
    #[allow(unused_variables)]
    pub fn open_top_level(&self, req: &crate::WindowRequest, intent: &crate::UserIntent) -> Result<(Self, crate::Backdrop), WindowError> {
        if req.size.0 == 0 || req.size.1 == 0 { return Err(WindowError::InvalidDimensions); }
        match &self.backend {
            Backend::Headless(h) => {
                if !h.caps.windows { return Err(WindowError::WindowCreateFailed); }
                let granted = crate::Backdrop::grant(req.backdrop, h.caps);
                let wa = h.work_area.map(|(_, _, w, h)| (w, h));
                let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, wa);
                let s = h.scale.clamp(0.25, 8.0);
                let (pw, ph) = ((f64::from(lw) * s).round().max(1.0) as u32, (f64::from(lh) * s).round().max(1.0) as u32);
                let mut child = HeadlessState::new(pw, ph, &req.title, granted, req.focus, h.work_area, h.caps);
                child.scale = s;
                Ok((Self::wrap(pw, ph, Backend::Headless(Box::new(child))), granted))
            }
            #[cfg(target_os = "linux")] Backend::X11(w) => { let (c, b) = w.open_top_level(req, intent)?; let (cw, ch) = c.initial_size(); Ok((Self::wrap(cw, ch, Backend::X11(c)), b)) }
            #[cfg(target_os = "linux")] Backend::Wayland(w) => { let (c, b) = w.open_top_level(req, intent)?; let (cw, ch) = c.initial_size(); Ok((Self::wrap(cw, ch, Backend::Wayland(c)), b)) }
            #[cfg(target_os = "windows")] Backend::Win32(w) => { let (c, b) = w.open_top_level(req)?; let (cw, ch) = c.initial_size(); Ok((Self::wrap(cw, ch, Backend::Win32(c)), b)) }
            #[cfg(target_os = "macos")] Backend::AppKit(w) => { let (c, b) = w.open_top_level(req)?; let (cw, ch) = c.initial_size(); Ok((Self::wrap(cw, ch, Backend::AppKit(c)), b)) }
        }
    }
    /// Logical monitor work area `(x, y, w, h)` for `scale`, or `None` when unknown.
    #[allow(unused_variables)]
    #[must_use] pub fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
        match &self.backend {
            Backend::Headless(h) => h.work_area,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.work_area_for_scale(scale),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.work_area(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.work_area_for_scale(scale),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.work_area(),
        }
    }
    /// Logical monitor work area `(x, y, w, h)` at this window's own scale.
    #[must_use] pub fn work_area(&self) -> Option<(i32, i32, u32, u32)> { self.work_area_for_scale(self.scale_factor()) }
    /// Configures a synthetic logical work area on a headless window for tests.
    #[allow(irrefutable_let_patterns)]
    pub fn set_work_area(&mut self, area: Option<(i32, i32, u32, u32)>) {
        if let Backend::Headless(h) = &mut self.backend {
            h.work_area = area;
            if let (Some(wa), Some(opts)) = (area, &h.dock) {
                h.dock_work_area = wa;
                let (dw, dh) = dock::headless_dock_size(opts.edge, opts.thickness_px, wa);
                (self.width, self.height) = (dw, dh);
                h.pixels.resize((dw as usize).saturating_mul(dh as usize).saturating_mul(4), 0);
            }
        }
    }
    /// Live-updates docked strip thickness (clamped to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`).
    pub fn set_dock_thickness(&mut self, thickness_px: u32) {
        let clamped = dock::clamp_dock_thickness(thickness_px);
        match &mut self.backend {
            Backend::Headless(h) => {
                if let Some(opts) = &mut h.dock {
                    opts.thickness_px = clamped;
                    let wa = h.work_area.unwrap_or(h.dock_work_area);
                    let (dw, dh) = dock::headless_dock_size(opts.edge, clamped, wa);
                    (self.width, self.height) = (dw, dh);
                    h.pixels.resize((dw as usize).saturating_mul(dh as usize).saturating_mul(4), 0);
                    h.queued.push(NativeEvent::Resize(dw, dh));
                    h.wake.store(true, Ordering::Release);
                }
            }
            #[cfg(target_os = "linux")] Backend::X11(w) => if let Some((nw, nh)) = w.set_dock_thickness(clamped) { (self.width, self.height) = (nw, nh); },
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_dock_thickness(clamped),
            #[cfg(target_os = "windows")] Backend::Win32(w) => if let Some((nw, nh)) = w.set_dock_thickness(clamped) { (self.width, self.height) = (nw, nh); },
            #[cfg(target_os = "macos")] Backend::AppKit(w) => if let Some((nw, nh)) = w.set_dock_thickness(clamped) { (self.width, self.height) = (nw, nh); },
        }
    }
    /// True when native OS desktop edge reservation succeeded (Wayland layer-shell, X11 outer-edge strut, Win32 AppBar, or headless dock).
    #[must_use] pub fn is_dock_reserved(&self) -> bool {
        match &self.backend {
            Backend::Headless(h) => h.dock_reserved,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.is_dock_reserved(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.is_dock_reserved(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.is_dock_reserved(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.is_dock_reserved(),
        }
    }
    /// Returns the docked desktop edge if this window was opened with [`WindowOpenOptions::dock`].
    #[must_use] pub fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        match &self.backend {
            Backend::Headless(h) => h.dock.as_ref().map(|d| d.edge),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.dock_edge(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.dock_edge(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.dock_edge(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.dock_edge(),
        }
    }
    /// Returns the [`crate::Backdrop`] granted by the platform for this window.
    #[must_use] pub fn granted_backdrop(&self) -> crate::Backdrop {
        match &self.backend {
            Backend::Headless(h) => h.backdrop,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.granted_backdrop(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.granted_backdrop(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.granted_backdrop(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.granted_backdrop(),
        }
    }
    /// Live-updates the window backdrop (clamped to platform capabilities) and returns the granted level.
    pub fn set_backdrop(&mut self, backdrop: crate::Backdrop) -> crate::Backdrop {
        match &mut self.backend {
            Backend::Headless(h) => { h.backdrop = crate::Backdrop::grant(backdrop, h.caps); h.backdrop }
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_backdrop(backdrop),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_backdrop(backdrop),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_backdrop(backdrop),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_backdrop(backdrop),
        }
    }
    /// Synchronizes internal surface geometry (such as Wayland `wp_viewport` destination) with a compositor-configured physical size without sending a resize request back to the OS.
    pub fn sync_configured_size(&mut self, width: u32, height: u32) {
        let (w, h) = (width.max(1), height.max(1));
        (self.width, self.height) = (w, h);
        match &mut self.backend {
            Backend::Headless(st) => st.pixels.resize((w as usize).saturating_mul(h as usize).saturating_mul(4), 0),
            #[cfg(target_os = "linux")] Backend::Wayland(win) => win.sync_configured_size(w, h),
            _ => {}
        }
    }
    /// Underlying OS event fd for host-driven event loops (Wayland / X11 on Linux).
    #[must_use] pub fn event_fd(&self) -> Option<i32> {
        match &self.backend {
            #[cfg(target_os = "linux")] Backend::X11(w) => w.event_fd(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.event_fd(),
            _ => None,
        }
    }
    /// Whether the event loop must also watch its fd for Wayland write readiness.
    #[must_use] pub fn wants_write(&self) -> bool {
        match &self.backend { #[cfg(target_os = "linux")] Backend::Wayland(w) => w.wants_write(), _ => false }
    }
    #[allow(unused_variables)]
    pub fn set_wayland_sync(&mut self, sync: bool) {
        #[cfg(target_os = "linux")] if let Backend::Wayland(w) = &mut self.backend { w.set_sync(sync); }
    }
    #[allow(unused_variables)]
    pub fn set_wayland_transient(&mut self, handle: &str) -> bool {
        match &mut self.backend { #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_transient(handle), _ => false }
    }
    #[allow(unused_variables)]
    pub fn set_wayland_activation_token(&mut self, token: &str) -> bool {
        match &mut self.backend { #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_activation_token(token), _ => false }
    }
    pub fn set_title(&mut self, title: &str) {
        match &mut self.backend {
            Backend::Headless(h) => h.title = title.to_owned(),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_title(title),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_title(title),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_title(title),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_title(title),
        }
    }
    pub fn set_visible(&mut self, visible: bool) {
        match &mut self.backend {
            Backend::Headless(h) => h.visible = visible,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_visible(visible),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_visible(visible),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_visible(visible),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_visible(visible),
        }
    }
    #[allow(unused_variables)]
    pub fn focus(&mut self, intent: &crate::UserIntent) -> bool {
        match &mut self.backend {
            Backend::Headless(h) => { h.focused = true; h.last_stamp = (intent.serial(), intent.time_ms()); true }
            #[cfg(target_os = "linux")] Backend::X11(w) => w.focus(intent),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.activate_with(std::ptr::null_mut(), None, intent),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.focus(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.focus(),
        }
    }
    /// Last native input `(serial, time_ms)` captured on pointer press/release or key down.
    #[allow(unreachable_patterns)]
    #[must_use] pub fn last_input_stamp(&self) -> (u32, u32) {
        match &self.backend {
            Backend::Headless(h) => h.last_stamp,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.last_input_stamp(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.last_input_stamp(),
            _ => (0, 0),
        }
    }
    /// Waits on `self`'s event source plus any additional plugin windows' fds under one OS sleep.
    #[allow(unused_variables)]
    pub fn wait_many_timeout(&mut self, extra_fds: &[i32], timeout_ms: Option<u32>) -> bool {
        if extra_fds.is_empty() { return self.wait_events_timeout(timeout_ms); }
        #[cfg(target_os = "linux")]
        {
            let mut all = Vec::with_capacity(extra_fds.len() + 1);
            if let Some(fd) = self.event_fd() { all.push(fd); }
            all.extend_from_slice(extra_fds);
            match &self.backend {
                Backend::X11(w) => return linux::poll_many_fds(&all, &w.wake_fd(), timeout_ms),
                Backend::Wayland(w) => return linux::poll_many_fds(&all, &w.wake_fd(), timeout_ms),
                Backend::Headless(_) => {}
            }
        }
        self.wait_events_timeout(timeout_ms)
    }
    #[allow(unreachable_patterns)]
    #[must_use] pub fn headless_title(&self) -> Option<&str> { match &self.backend { Backend::Headless(h) => Some(&h.title), _ => None } }
    #[allow(unreachable_patterns)]
    #[must_use] pub fn headless_visible(&self) -> Option<bool> { match &self.backend { Backend::Headless(h) => Some(h.visible), _ => None } }
    #[allow(unreachable_patterns)]
    #[must_use] pub fn headless_backdrop(&self) -> Option<crate::Backdrop> { match &self.backend { Backend::Headless(h) => Some(h.backdrop), _ => None } }
    #[allow(unreachable_patterns)]
    #[must_use] pub fn headless_focused(&self) -> Option<bool> { match &self.backend { Backend::Headless(h) => Some(h.focused), _ => None } }
    pub fn wake_handle(&self) -> WakeHandle {
        match &self.backend {
            Backend::Headless(h) => WakeHandle(WakeInner::Headless(Arc::clone(&h.wake))),
            #[cfg(target_os = "linux")] Backend::X11(w) => WakeHandle(WakeInner::EventFd(w.wake_fd())),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => WakeHandle(WakeInner::EventFd(w.wake_fd())),
            #[cfg(target_os = "windows")] Backend::Win32(w) => WakeHandle(WakeInner::Win32(w.wake())),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => WakeHandle(WakeInner::AppKit(w.wake())),
        }
    }
    pub fn scale_factor(&self) -> f64 {
        match &self.backend {
            Backend::Headless(h) => h.scale,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.scale_factor(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.scale_factor(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.scale_factor(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.scale_factor(),
        }
    }
    pub fn set_scale(&mut self, scale: f64) {
        match &mut self.backend {
            Backend::Headless(h) if scale.is_finite() && scale > 0.0 => h.scale = scale.clamp(0.25, 8.0),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_scale(scale),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_scale(scale),
            _ => {}
        }
    }
    pub fn clipboard_get(&self) -> Option<String> {
        match &self.backend {
            Backend::Headless(h) => h.clipboard.clone(),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.clipboard_get(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.clipboard_get(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.clipboard_get(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.clipboard_get(),
        }
    }
    pub fn clipboard_set(&mut self, text: &str) -> bool {
        match &mut self.backend {
            Backend::Headless(h) => { h.clipboard = Some(text.to_owned()); true }
            #[cfg(target_os = "linux")] Backend::X11(w) => w.clipboard_set(text),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.clipboard_set(text),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.clipboard_set(text),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.clipboard_set(text),
        }
    }
    pub fn refresh_hz(&self) -> f64 { match &self.backend { #[cfg(target_os = "linux")] Backend::X11(w) => w.refresh_hz(), _ => 60.0 } }
    #[allow(unused_variables)]
    pub fn forward_key_to_parent(&mut self, key: NativeKey, mods: NativeMods, pressed: bool) { match &mut self.backend { #[cfg(target_os = "linux")] Backend::X11(w) => w.forward_key_to_parent(key, mods, pressed), _ => {} } }
    /// Publishes the keys the editor keeps; the window passes every other key to the host as it arrives.
    #[allow(unused_variables)]
    pub fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        match &mut self.backend {
            Backend::Headless(_) => {}
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_key_claims(claims),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_key_claims(claims),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_key_claims(claims),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_key_claims(claims),
        }
    }
    #[allow(unused_variables)]
    pub fn set_keyboard_focus(&mut self, focused: bool) {
        match &mut self.backend {
            Backend::Headless(h) => h.focused = focused,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_keyboard_focus(focused),
            #[cfg(target_os = "linux")] Backend::Wayland(_) => {}
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_keyboard_focus(focused),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_keyboard_focus(focused),
        }
    }
    #[allow(unused_variables)]
    pub fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        match &mut self.backend {
            Backend::Headless(h) => {
                let woke = h.wake.swap(false, Ordering::AcqRel);
                #[cfg(not(target_arch = "wasm32"))]
                if !woke && let Some(ms) = timeout_ms && ms > 0 { std::thread::sleep(std::time::Duration::from_millis(u64::from(ms.min(2)))); return h.wake.swap(false, Ordering::AcqRel); }
                woke
            }
            #[cfg(target_os = "linux")] Backend::X11(w) => w.wait_events_timeout(timeout_ms),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.wait_events_timeout(timeout_ms),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.wait_events_timeout(timeout_ms),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.wait_events_timeout(timeout_ms),
        }
    }
    #[allow(unused_variables)]
    pub fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        match &mut self.backend {
            Backend::Headless(h) => out.append(&mut h.queued),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.poll_events(out),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.poll_events(out),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.poll_events(out),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.poll_events(out),
        }
        out.append(&mut self.dnd_pending);
        #[cfg(not(target_arch = "wasm32"))]
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), out);
    }
    /// Queues a synthetic [`NativeEvent`] on headless windows (for integration tests and offscreen hosts).
    #[allow(irrefutable_let_patterns)]
    pub fn push_event(&mut self, ev: NativeEvent) {
        if let Backend::Headless(h) = &mut self.backend { h.queued.push(ev); h.wake.store(true, Ordering::Release); }
    }
    /// Drains pending inbound OS file-drop events.
    pub fn poll_file_drops(&mut self, out: &mut Vec<crate::dnd::InboundDropEvent>) {
        match &mut self.backend {
            Backend::Headless(h) => out.append(&mut h.file_drops),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.poll_file_drops(out),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.poll_file_drops(out),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.poll_file_drops(out),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.poll_file_drops(out),
        }
    }
    /// Queues a synthetic inbound OS file-drop event on headless windows.
    #[allow(irrefutable_let_patterns)]
    pub fn push_file_drop(&mut self, ev: crate::dnd::InboundDropEvent) {
        if let Backend::Headless(h) = &mut self.backend { h.file_drops.push(ev); h.wake.store(true, Ordering::Release); }
    }
    pub fn present_rgba8(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), WindowError> {
        let exp = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).ok_or(WindowError::InvalidDimensions)?;
        if width == 0 || height == 0 || rgba.len() != exp { return Err(WindowError::InvalidDimensions); }
        self.width = width; self.height = height;
        match &mut self.backend {
            Backend::Headless(h) => { h.pixels.clear(); h.pixels.extend_from_slice(rgba); Ok(()) }
            #[cfg(target_os = "linux")] Backend::X11(w) => w.present_rgba8(width, height, rgba),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.present_rgba8(width, height, rgba),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.present_rgba8(width, height, rgba),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.present_rgba8(width, height, rgba),
        }
    }
    pub fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        self.min_size = min.filter(|&(w, h)| w > 0 && h > 0);
        #[cfg(target_os = "windows")]
        if let Backend::Win32(window) = &mut self.backend { window.set_min_size(self.min_size); }
        #[cfg(target_os = "macos")]
        if let Backend::AppKit(window) = &mut self.backend { window.set_min_size(self.min_size); }
    }
    pub const fn min_size(&self) -> Option<(u32, u32)> { self.min_size }
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 { return; }
        self.width = width; self.height = height;
        match &mut self.backend {
            Backend::Headless(h) => h.pixels.resize((width as usize).saturating_mul(height as usize).saturating_mul(4), 0),
            #[cfg(target_os = "linux")] Backend::X11(w) => w.resize(width, height),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.resize(width, height),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.resize(width, height),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.resize(width, height),
        }
    }
    pub const fn size(&self) -> (u32, u32) { (self.width, self.height) }
    /// Returns the active OS pointer cursor shape.
    #[must_use] pub const fn cursor(&self) -> NativeCursor { self.cursor }
    /// Sets the OS pointer cursor icon (deduplicated when unchanged).
    pub fn set_cursor(&mut self, cursor: NativeCursor) {
        if self.cursor == cursor { return; }
        self.cursor = cursor;
        match &mut self.backend {
            Backend::Headless(_) => {}
            #[cfg(target_os = "linux")] Backend::X11(w) => w.set_cursor(cursor),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.set_cursor(cursor),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.set_cursor(cursor),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.set_cursor(cursor),
        }
    }
    /// Returns the OS-native surface handle for zero-unsafe GPU swapchain creation, or `None` on headless windows.
    #[must_use]
    pub fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        match &self.backend {
            Backend::Headless(_) => None,
            #[cfg(target_os = "linux")] Backend::X11(w) => w.raw_surface_handle(),
            #[cfg(target_os = "linux")] Backend::Wayland(w) => w.raw_surface_handle(),
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.raw_surface_handle(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.raw_surface_handle(),
        }
    }
    #[allow(unreachable_patterns)]
    pub fn headless_pixels(&self) -> Option<&[u8]> { match &self.backend { Backend::Headless(h) => Some(&h.pixels), _ => None } }
    pub fn pixels(&self) -> Option<&[u8]> { self.headless_pixels() }
    /// Drains outbound file drags recorded on headless windows.
    #[allow(unreachable_patterns)]
    pub fn take_outbound_drags(&mut self) -> Vec<(Vec<std::path::PathBuf>, Option<crate::dnd::DragPreview>)> {
        match &mut self.backend { Backend::Headless(h) => std::mem::take(&mut h.outbound_drags), _ => Vec::new() }
    }
    /// Starts a native OS outbound file drag to the host DAW or desktop via `matari-audio-drag-and-drop`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_file_drag(&mut self, paths: Vec<std::path::PathBuf>, preview: Option<crate::dnd::DragPreview>) -> Result<(), String> {
        use matari_audio_drag_and_drop as dnd;
        let mut files = dnd::FileSet::try_from_paths(paths).map_err(|e| e.to_string())?;
        if let Some(p) = &preview {
            let bgra = dnd_outbound::rgba8_to_premul_bgra8(&p.rgba8);
            let img = dnd::DragImage::new(p.width as usize, p.height as usize, bgra).map_err(|e| format!("{e:?}"))?;
            files = files.with_preview(dnd::DragPreview::Bitmap(img));
        }
        if let Backend::Headless(h) = &mut self.backend {
            h.outbound_drags.push((files.into_paths(), preview));
            h.queued.extend([NativeEvent::OutboundDrag(crate::dnd::OutboundDragEvent::Started), NativeEvent::OutboundDrag(crate::dnd::OutboundDragEvent::Finished(crate::dnd::OutboundDragOutcome::Copied))]);
            h.wake.store(true, Ordering::Release);
            return Ok(());
        }
        let Some(raw) = self.raw_surface_handle() else { return Err("window has no native surface handle".into()); };
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), &mut self.dnd_pending);
        #[cfg(target_os = "windows")]
        let win32_pre_up_seq = if let Backend::Win32(w) = &mut self.backend { Some(w.prepare_outbound_drag()) } else { None };
        let (start_res, adapter_err) = {
            let mut adapter = dnd_outbound::RawDragAdapter { raw, backend: &mut self.backend, start_err: None };
            let res = self.dnd_ctrl.start_outbound(&mut adapter, files).map_err(|e| format!("{e:?}"));
            (res, adapter.start_err)
        };
        #[cfg(target_os = "windows")]
        if let (Some(seq), Backend::Win32(w)) = (win32_pre_up_seq, &mut self.backend) {
            w.finish_outbound_drag(seq);
        }
        crate::dnd::map_dnd_events(self.dnd_ctrl.update(), &mut self.dnd_pending);
        if !self.dnd_pending.is_empty() { self.wake_handle().wake(); }
        start_res?;
        adapter_err.map_or(Ok(()), Err)
    }
    pub fn close(self) {}
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.dnd_ctrl.cancel_outbound();
        match &mut self.backend {
            Backend::Headless(_) => {}
            #[cfg(target_os = "linux")] Backend::X11(w) => w.destroy(),
            #[cfg(target_os = "linux")] Backend::Wayland(_) => {}
            #[cfg(target_os = "windows")] Backend::Win32(w) => w.destroy(),
            #[cfg(target_os = "macos")] Backend::AppKit(w) => w.destroy(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")] #[test]
    fn linux_eventfd_wake_handle_wakes_poll_immediately() {
        let wfd = Arc::new(linux::WakeFd::new());
        assert!(wfd.raw() >= 0, "eventfd creation must succeed on Linux");
        let handle = WakeHandle(WakeInner::EventFd(Arc::clone(&wfd)));
        assert_eq!(linux::poll_two_fds(-1, &wfd, Some(0)), (false, false, false));
        handle.wake(); handle.wake();
        assert_eq!(wfd.drain(), 1, "repeat wakes before a drain must cost one eventfd write");
        let h2 = handle.clone();
        let t = std::thread::spawn(move || { h2.wake(); });
        let (_, woke, disc) = linux::poll_two_fds(-1, &wfd, Some(500));
        t.join().expect("join");
        assert!(woke && !disc, "eventfd WakeHandle must wake poll_two_fds from another thread");
        assert_eq!(linux::poll_two_fds(-1, &wfd, Some(0)), (false, false, false), "eventfd must be drained after wake");
    }

    #[cfg(target_os = "linux")] #[test]
    fn linux_poll_two_fds_detects_pollhup_disconnect() {
        unsafe extern "C" {
            fn pipe(fds: *mut std::ffi::c_int) -> std::ffi::c_int;
            fn close(fd: std::ffi::c_int) -> std::ffi::c_int;
        }
        let mut fds = [-1; 2];
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        unsafe { close(fds[1]); }
        let wfd = linux::WakeFd::new();
        let (ready, woke, disc) = linux::poll_two_fds(fds[0], &wfd, Some(50));
        unsafe { close(fds[0]); }
        assert!(!ready && !woke && disc, "closed pipe write end must report POLLHUP disconnect");
    }

    #[cfg(target_os = "linux")] #[test]
    fn x11_clipboard_type_checking_and_decoding() {
        let atoms = linux::X11ClipboardAtoms { utf8_string: 100, string: 31, text_plain_utf8: 101, incr: 102 };
        assert_eq!(linux::decode_x11_clipboard_bytes(100, 8, "Hello \u{1F3B5}".as_bytes(), atoms).as_deref(), Some("Hello \u{1F3B5}"));
        assert_eq!(linux::decode_x11_clipboard_bytes(101, 8, b"text/plain utf8", atoms).as_deref(), Some("text/plain utf8"));
        assert_eq!(linux::decode_x11_clipboard_bytes(31, 8, b"Caf\xe9", atoms).as_deref(), Some("Caf\u{00E9}"));
        assert_eq!(linux::decode_x11_clipboard_bytes(100, 8, &[0xFF, 0xFE, 0x80], atoms), None, "invalid UTF-8 must be rejected");
        assert_eq!(linux::decode_x11_clipboard_bytes(200, 8, b"\x89PNG\r\n", atoms), None, "image/png MIME type must be rejected");
        assert_eq!(linux::decode_x11_clipboard_bytes(100, 32, b"abcd", atoms), None, "non-8-bit format must be rejected");
    }

    #[cfg(target_os = "linux")] #[test]
    fn x11_clipboard_incr_chunk_assembly() {
        let atoms = linux::X11ClipboardAtoms { utf8_string: 100, string: 31, text_plain_utf8: 101, incr: 102 };
        let mut incr = linux::IncrAssembler::new(atoms);
        assert_eq!(incr.push_chunk(100, 8, &[b'H', b'i', b' ', 0xF0, 0x9F]), Ok(true));
        assert_eq!(incr.push_chunk(100, 8, &[0x8E, 0xB5]), Ok(true));
        assert_eq!(incr.push_chunk(100, 8, &[]), Ok(false));
        assert_eq!(incr.finish().as_deref(), Some("Hi \u{1F3B5}"));

        let mut bad_mime = linux::IncrAssembler::new(atoms);
        assert_eq!(bad_mime.push_chunk(999, 8, b"PNGDATA"), Err(()));

        let mut too_big = linux::IncrAssembler::new(atoms);
        let half = vec![b'a'; 600 * 1024];
        assert_eq!(too_big.push_chunk(100, 8, &half), Ok(true));
        assert_eq!(too_big.push_chunk(100, 8, &half), Err(()), "INCR > 1 MiB must be rejected");
    }

    #[cfg(target_os = "linux")] #[test]
    fn wayland_fractional_scale_and_viewport_plan() {
        let (mut pending, mut input_scale, mut evs) = (None, 1.0f32, Vec::new());
        assert_eq!(linux::apply_preferred_scale(&mut pending, &mut input_scale, &mut evs, 0), None);
        assert!(pending.is_none() && evs.is_empty());
        assert_eq!(linux::apply_preferred_scale(&mut pending, &mut input_scale, &mut evs, 180), Some(1.5));
        assert_eq!((pending.take(), input_scale, &evs[..]), (Some(1.5), 1.5, &[NativeEvent::ScaleChanged(1.5)][..]));
        assert_eq!(linux::apply_preferred_scale(&mut pending, &mut input_scale, &mut evs, 180), Some(1.5));
        assert!(pending.is_none() && evs.len() == 1, "identical preferred_scale must not emit duplicate ScaleChanged");
        (pending, input_scale) = (None, 2.0);
        assert_eq!(pending.take(), None, "poll_events must not clobber explicit host set_scale(2.0)");
        assert_eq!(linux::apply_preferred_scale(&mut pending, &mut input_scale, &mut evs, 180), Some(1.5));
        assert_eq!((pending.take(), input_scale, &evs[..]), (Some(1.5), 1.5, &[NativeEvent::ScaleChanged(1.5), NativeEvent::ScaleChanged(1.5)][..]));
        assert_eq!(linux::surface_scale_plan(900, 600, 1.5, true, 4), (Some(1), Some((600, 400))));
        assert_eq!(linux::surface_scale_plan(1201, 801, 1.5, true, 4), (Some(1), Some((801, 534))));
        assert_eq!(linux::surface_scale_plan(900, 600, 1.5, true, 2), (None, Some((600, 400))));
        assert_eq!(linux::surface_scale_plan(1200, 800, 2.0, false, 4), (Some(2), None));
        assert_eq!(linux::surface_scale_plan(1200, 800, 2.0, false, 2), (None, None));
    }

    #[cfg(target_os = "linux")] #[test]
    fn wayland_press_serial_ignores_release_and_retires_prior_source() {
        use matari_audio_drag_and_drop as dnd;
        struct P(Option<dnd::WaylandReporter>);
        impl dnd::WaylandRuntimePort for &mut P {
            type Error = std::io::Error;
            fn start_drag(self, _: dnd::FileSet, r: dnd::WaylandReporter) -> Result<dnd::SessionRoute, Self::Error> {
                self.0 = Some(r);
                Ok(dnd::SessionRoute { protocol: dnd::NativeProtocol::WaylandDataDevice, source: dnd::SourceContext::Wayland })
            }
        }
        struct A<'a>(&'a mut P);
        impl dnd::ToolkitAdapter for A<'_> {
            type Error = std::io::Error;
            fn outbound_route(&self) -> Option<dnd::SessionRoute> {
                Some(dnd::SessionRoute { protocol: dnd::NativeProtocol::WaylandDataDevice, source: dnd::SourceContext::Wayland })
            }
            fn schedule_outbound(&mut self, t: dnd::StartTicket) -> Result<(), dnd::RejectedStart<Self::Error>> {
                t.start_wayland(&mut *self.0).map_err(|e| panic!("{e}"))
            }
            fn drive_inbound(&mut self, _: &mut dyn dnd::InboundHandler) -> Result<dnd::InboundDisposition, Self::Error> {
                Ok(dnd::InboundDisposition::Unhandled)
            }
        }
        unsafe extern "C" fn noop_destroy(_: linux::Ptr) {}
        unsafe extern "C" fn noop_mf(_: linux::Ptr, _: u32, _: *const c_void, _: u32, _: u32, _: ...) -> linux::Ptr { std::ptr::null_mut() }
        unsafe extern "C" fn noop_add(_: linux::Ptr, _: *const *const c_void, _: linux::Ptr) -> std::ffi::c_int { 0 }
        let tmp = std::env::temp_dir().join(format!("morf_wl_ser_{}.wav", std::process::id()));
        std::fs::write(&tmp, b"RIFF").unwrap();
        let (mut ctrl, mut p) = (dnd::Controller::new(), P(None));
        ctrl.start_outbound(&mut A(&mut p), dnd::FileSet::try_from_paths([tmp.clone()]).unwrap()).unwrap();
        let src_ptr = Box::into_raw(Box::new(dnd_outbound::make_test_source(Vec::new(), p.0.take().unwrap())));
        let mut st = linux::WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        st.outbound_sources.push(src_ptr);
        st.record_pointer_button(55, 100, 0);
        assert_eq!(st.last_press_serial, 0, "release must not set press serial");
        assert!(!unsafe { (*src_ptr).is_terminal() }, "release must not retire prior source");
        st.record_pointer_button(77, 110, 1);
        assert_eq!(st.last_press_serial, 77);
        assert!(unsafe { (*src_ptr).is_terminal() }, "new press must retire prior non-terminal source");
        st.record_pointer_button(88, 120, 0);
        assert_eq!(st.last_press_serial, 77, "subsequent release must never clobber last_press_serial");
        assert!(dnd_outbound::sweep_outbound_sources(&mut st.outbound_sources, noop_mf, false));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn win32_unicode_clipboard_requires_nul_and_valid_utf16() {
        assert_eq!(decode_win32_unicode_clipboard(&[b'O' as u16, b'K' as u16, 0, b'X' as u16]).as_deref(), Some("OK"));
        assert_eq!(decode_win32_unicode_clipboard(&[b'O' as u16, b'K' as u16]), None, "unterminated buffer must be rejected");
        assert_eq!(decode_win32_unicode_clipboard(&[0xD800, 0]), None, "unpaired UTF-16 surrogate must be rejected");
    }

    #[test]
    fn headless_backdrop_grant_live_toggle_and_sync_configured_size() {
        let opts = WindowOpenOptions {
            dock: Some(crate::shell::DockOptions::new(crate::shell::DockEdge::Left, 180, None)),
            backdrop: crate::Backdrop::Frosted,
        };
        let mut win = NativeWindow::open_with_options(ParentWindow::Headless, 400, 300, "MORF — Dock", opts).expect("open");
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Frosted);
        assert_eq!(win.set_backdrop(crate::Backdrop::Translucent), crate::Backdrop::Translucent);
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Translucent);
        win.set_window_caps(crate::WindowCaps { windows: true, transient: true, positioning: true, backdrop: crate::Backdrop::Opaque });
        assert_eq!(win.granted_backdrop(), crate::Backdrop::Opaque);
        assert_eq!(win.set_backdrop(crate::Backdrop::Frosted), crate::Backdrop::Opaque);

        win.sync_configured_size(320, 900);
        assert_eq!(win.size(), (320, 900));
        assert_eq!(win.headless_pixels().expect("pixels").len(), 320 * 900 * 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_surface_scale_plan_updates_viewport_destination_on_resize() {
        // Initial 200x1080 logical @ 1.5x -> 300x1620 physical -> wp_viewport dst (200, 1080)
        assert_eq!(linux::surface_scale_plan(300, 1620, 1.5, true, 5), (Some(1), Some((200, 1080))));
        // After dock thickness resize to 320x1080 logical @ 1.5x -> 480x1620 physical -> wp_viewport dst (320, 1080)
        assert_eq!(linux::surface_scale_plan(480, 1620, 1.5, true, 5), (Some(1), Some((320, 1080))));
        // Integer 2x without viewporter keeps buffer_scale=2 and no viewport dst
        assert_eq!(linux::surface_scale_plan(640, 2160, 2.0, false, 5), (Some(2), None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_blur_region_extent_matches_viewport_plan_and_transitions_cleanly() {
        // Logical extent must match `surface_scale_plan` (.round(), NOT .ceil()) to prevent 1px blur halo bleed.
        for &(pw, ph, scale) in &[(800, 600, 1.0), (900, 600, 1.5), (1201, 801, 1.5), (1001, 626, 1.25), (0, 0, 1.0)] {
            let ext = linux::wayland_surface_logical_extent(pw, ph, scale);
            let (_, vp_dst) = linux::surface_scale_plan(pw, ph, scale, true, 5);
            assert_eq!(vp_dst, Some(ext), "blur region must match wp_viewport dst for ({pw}x{ph} @ {scale}x)");
        }
        assert_eq!(linux::wayland_surface_logical_extent(1201, 801, 1.5), (801, 534));
        assert_eq!(linux::wayland_surface_logical_extent(1001, 626, 1.25), (801, 501));
        assert_eq!(linux::wayland_surface_logical_extent(800, 600, f64::NAN), (800, 600));
        assert_eq!(linux::wayland_surface_logical_extent(800, 600, -2.0), (800, 600));
        let (big_w, big_h) = linux::wayland_surface_logical_extent(u32::MAX, u32::MAX, 0.25);
        assert!(big_w < i32::MAX / 2 && big_h < i32::MAX / 2, "must stay well below i32::MAX to prevent pixman overflow");

        // Pure state-transition planner: updates on resize/scale, deduplicates no-ops, skips Translucent,
        // and retries cleanly when cache stayed None (e.g. after a failed region allocation).
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Frosted, 800, 600, 1.0, None), Some((800, 600)));
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Frosted, 800, 600, 1.0, Some((800, 600))), None);
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Frosted, 1500, 900, 1.0, Some((800, 600))), Some((1500, 900)));
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Frosted, 1500, 900, 1.5, Some((1500, 900))), Some((1000, 600)));
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Translucent, 1500, 900, 1.5, None), None);
        assert_eq!(linux::plan_backdrop_region(crate::Backdrop::Opaque, 1500, 900, 1.5, None), Some((1000, 600)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_backdrop_cap_requires_advertised_blur_property_for_frosted() {
        assert_eq!(linux::x11_backdrop_cap(false, false), crate::Backdrop::Opaque);
        assert_eq!(linux::x11_backdrop_cap(false, true), crate::Backdrop::Opaque);
        assert_eq!(linux::x11_backdrop_cap(true, false), crate::Backdrop::Translucent);
        assert_eq!(linux::x11_backdrop_cap(true, true), crate::Backdrop::Frosted);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_window_set_cursor_caches_last_cursor() {
        if std::env::var_os("DISPLAY").is_none() { return; }
        let Ok(mut win) = linux::X11Window::open_with_options(0, 64, 64, &WindowOpenOptions::default()) else { return; };
        win.set_cursor(NativeCursor::Pointer);
        let first_id = win.cur_cursor;
        assert_ne!(first_id, 0, "XCreateFontCursor should allocate a non-zero cursor handle");
        // Calling set_cursor again with the same NativeCursor must NOT free & recreate the X11 cursor.
        win.set_cursor(NativeCursor::Pointer);
        assert_eq!(win.cur_cursor, first_id, "unchanged cursor must reuse existing X11 cursor without recreating it");
        win.set_cursor(NativeCursor::Default);
        assert_eq!(win.cur_cursor, 0, "Default cursor should undefine custom cursor");
        win.set_cursor(NativeCursor::Default);
        assert_eq!(win.cur_cursor, 0);
        win.destroy();
    }
}