//! Native Linux X11 window backend (`libX11.so.6`, `libXext.so.6` MIT-SHM, `libXrandr.so.2`).

#[cfg(not(target_pointer_width = "64"))]
compile_error!("morf-os X11 FFI requires a 64-bit LP64 target");

use super::linux_sys::{
    POLLIN, PollFd, Ptr, WakeFd, dlclose, dlopen, poll, poll_many_fds_detailed_with_disc,
    x11_keysym, x11_mods,
};
use super::{
    ClipboardReadResult, CpuDamagePlan, CpuSlotDamageTracker, CpuSurfaceAlpha, NativeButton,
    NativeButtons, NativeCursor, NativeEvent, NativeImeEvent, NativeInputQueue, NativeKey,
    NativeMods, RawSurfaceHandle, ResetReason, ScaleState, WindowError, apply_pointer_reset,
    rgba8_to_bgra8_for_surface_plan, x11_button,
};
use std::ffi::{CStr, c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};
use std::os::fd::AsRawFd;
use std::ptr::{null, null_mut};
use std::sync::Arc;

const _: () = assert!(
    std::mem::size_of::<c_long>() == 8
        && std::mem::size_of::<c_ulong>() == 8
        && std::mem::size_of::<Ptr>() == 8
);

unsafe extern "C" {
    fn free(ptr: *mut c_void);
    fn shmget(key: c_int, size: usize, shmflg: c_int) -> c_int;
    fn shmat(shmid: c_int, shmaddr: *const c_void, shmflg: c_int) -> *mut c_void;
    fn shmdt(shmaddr: *const c_void) -> c_int;
    fn shmctl(shmid: c_int, cmd: c_int, buf: *mut c_void) -> c_int;
}

const IPC_PRIVATE: c_int = 0;
const IPC_CREAT: c_int = 0o1000;
const IPC_RMID: c_int = 0;

#[repr(C, align(8))]
struct XEventBuf([i32; 48]);

// Closed set of Xlib union views. Only C integers and raw pointers are admissible.
// The event tag selects the meaningful layout in the decoder below.
macro_rules! event_views {
    ($($name:ident: $ty:ty),+ $(,)?) => { impl XEventBuf { $(
        fn $name(&self) -> &$ty {
            const { assert!(size_of::<$ty>() <= size_of::<XEventBuf>() && align_of::<$ty>() <= align_of::<XEventBuf>()); }
            unsafe { &*std::ptr::from_ref(self).cast::<$ty>() }
        }
    )+ } };
}
event_views! {
   any: XAnyEvent,
   selection: XSelectionEvent,
   property: XPropertyEvent,
   configure: XConfigureEvent,
   client_message: XClientMessageEvent,
   destroy: XDestroyWindowEvent,
   unmap: XUnmapEvent,
   map: XMapEvent,
   visibility: XVisibilityEvent,
   reparent: XReparentEvent,
   motion: XMotionEvent,
   focus: XFocusChangeEvent,
   selection_request: XSelectionRequestEvent,
   button: super::dnd_outbound::XButtonEvent,
   key: XKeyEvent,
   shm_completion: XShmCompletionEvent,
}

const _: () =
    assert!(std::mem::align_of::<XEventBuf>() == 8 && std::mem::size_of::<XEventBuf>() == 192);
#[repr(C)]
struct XAnyEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
}
#[repr(C)]
#[allow(dead_code)]
struct XWindowAttributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    depth: c_int,
    visual: Ptr,
    _pad: [u64; 13],
}
const _: () = assert!(
    std::mem::offset_of!(XWindowAttributes, x) == 0
        && std::mem::offset_of!(XWindowAttributes, y) == 4
        && std::mem::offset_of!(XWindowAttributes, width) == 8
        && std::mem::offset_of!(XWindowAttributes, height) == 12
        && std::mem::offset_of!(XWindowAttributes, border_width) == 16
        && std::mem::offset_of!(XWindowAttributes, depth) == 20
        && std::mem::offset_of!(XWindowAttributes, visual) == 24
        && std::mem::size_of::<XWindowAttributes>() == 136
        && std::mem::align_of::<XWindowAttributes>() == 8
);
#[repr(C)]
struct XSetWindowAttributes {
    bg_pixmap: c_ulong,
    bg_pixel: c_ulong,
    border_pixmap: c_ulong,
    border_pixel: c_ulong,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    event_mask: c_long,
    do_not_propagate_mask: c_long,
    override_redirect: c_int,
    colormap: c_ulong,
    cursor: c_ulong,
}
#[repr(C)]
#[allow(dead_code)]
struct XImageFuncs {
    create_image: Ptr,
    destroy_image: Option<unsafe extern "C" fn(*mut XImage) -> c_int>,
    get_pixel: Ptr,
    put_pixel: Ptr,
    sub_image: Ptr,
    add_pixel: Ptr,
}
#[repr(C)]
#[allow(dead_code)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: *mut c_char,
    f: XImageFuncs,
}
const _: () =
    assert!(std::mem::offset_of!(XImage, data) == 16 && std::mem::size_of::<XImage>() == 136);
#[repr(C)]
struct XShmSegmentInfo {
    shmseg: c_ulong,
    shmid: c_int,
    shmaddr: *mut c_char,
    read_only: c_int,
}
#[repr(C)]
struct XShmCompletionEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    drawable: c_ulong,
    major_code: c_int,
    minor_code: c_int,
    shmseg: c_ulong,
    offset: c_ulong,
}
#[repr(C)]
struct XSelectionRequestEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    owner: c_ulong,
    requestor: c_ulong,
    selection: c_ulong,
    target: c_ulong,
    property: c_ulong,
    time: c_ulong,
}
#[repr(C)]
struct XSelectionEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    requestor: c_ulong,
    selection: c_ulong,
    target: c_ulong,
    property: c_ulong,
    time: c_ulong,
}
#[repr(C)]
struct XPropertyEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    atom: c_ulong,
    time: c_ulong,
    state: c_int,
}
#[repr(C)]
struct XFocusChangeEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    mode: c_int,
    detail: c_int,
}
/// Filters out X11 `NotifyPointer` (5) and `NotifyPointerRoot` (6) pseudo-focus notifications,
/// which track the pointer window during focus transitions on an ancestor/root rather than real
/// keyboard focus ownership (e.g. `FocusOut(NotifyPointer)` fires immediately before
/// `FocusIn(NotifyAncestor)` when switching focus from host parent to embedded child).
#[inline]
const fn x11_is_real_focus_event(detail: c_int) -> bool {
    const NOTIFY_POINTER: c_int = 5;
    const NOTIFY_POINTER_ROOT: c_int = 6;
    detail != NOTIFY_POINTER && detail != NOTIFY_POINTER_ROOT
}

/// Computes the X11 `XSetWindowBackground` pixel value for sRGB `rgba` given visual `depth` and
/// `granted_backdrop`.
///
/// Translucent / frosted ARGB32 windows keep `0x0000_0000` (fully transparent) so X11 never
/// paints an opaque rectangle behind translucent chrome during resize or expose. Opaque windows
/// use `0xFF_RRGGBB` on 32-bit visuals and `0x00_RRGGBB` on 24-bit TrueColor visuals.
#[inline]
pub(super) const fn x11_background_pixel(
    depth: u32,
    granted_backdrop: crate::Backdrop,
    rgba: [u8; 4],
) -> u32 {
    if depth == 32 && !matches!(granted_backdrop, crate::Backdrop::Opaque) {
        return 0x0000_0000;
    }
    let rgb = ((rgba[0] as u32) << 16) | ((rgba[1] as u32) << 8) | (rgba[2] as u32);
    if depth == 32 { 0xFF00_0000 | rgb } else { rgb }
}
#[repr(C)]
struct XClientMessageEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    message_type: c_ulong,
    format: c_int,
    data: [c_long; 5],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct XKeyEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}
#[repr(C)]
struct XMotionEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    is_hint: c_char,
    same_screen: c_int,
}
#[repr(C)]
struct XDestroyWindowEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    event: c_ulong,
    window: c_ulong,
}
#[repr(C)]
struct XUnmapEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    event: c_ulong,
    window: c_ulong,
    from_configure: c_int,
}
#[repr(C)]
struct XMapEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    event: c_ulong,
    window: c_ulong,
    override_redirect: c_int,
}
#[repr(C)]
struct XVisibilityEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    window: c_ulong,
    state: c_int,
}
#[repr(C)]
struct XReparentEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    event: c_ulong,
    window: c_ulong,
    parent: c_ulong,
    x: c_int,
    y: c_int,
    override_redirect: c_int,
}
#[repr(C)]
struct XConfigureEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    event: c_ulong,
    window: c_ulong,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    above: c_ulong,
    override_redirect: c_int,
}
#[repr(C)]
#[allow(dead_code)]
struct XVisualInfo {
    visual: Ptr,
    visualid: c_ulong,
    screen: c_int,
    depth: c_int,
    class: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    colormap_size: c_int,
    bits_per_rgb: c_int,
}
#[repr(C)]
struct XSizeHints {
    flags: c_long,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    min_w: c_int,
    min_h: c_int,
    max_w: c_int,
    max_h: c_int,
    width_inc: c_int,
    height_inc: c_int,
    min_aspect_x: c_int,
    min_aspect_y: c_int,
    max_aspect_x: c_int,
    max_aspect_y: c_int,
    base_width: c_int,
    base_height: c_int,
    win_gravity: c_int,
}
#[repr(C)]
struct XPoint {
    x: c_short,
    y: c_short,
}
#[repr(C)]
struct XimStyles {
    count_styles: u16,
    supported_styles: *mut c_ulong,
}
#[repr(C)]
struct XimCallback {
    client_data: Ptr,
    callback: Option<unsafe extern "C" fn(Ptr, Ptr, Ptr)>,
}
#[repr(C)]
struct XimText {
    length: u16,
    feedback: *mut c_ulong,
    encoding_is_wchar: c_int,
    string: *mut c_char,
}
#[repr(C)]
struct XimPreeditDrawCallbackStruct {
    caret: c_int,
    chg_first: c_int,
    chg_length: c_int,
    text: *mut XimText,
}
#[repr(C)]
struct XrrModeInfo {
    id: c_ulong,
    width: c_uint,
    height: c_uint,
    dot_clock: c_ulong,
    h_sync_start: c_uint,
    h_sync_end: c_uint,
    h_total: c_uint,
    h_skew: c_uint,
    v_sync_start: c_uint,
    v_sync_end: c_uint,
    v_total: c_uint,
    name: *mut c_char,
    name_len: c_uint,
    mode_flags: c_ulong,
}
#[repr(C)]
struct XrrScreenResources {
    timestamp: c_ulong,
    config_timestamp: c_ulong,
    ncrtc: c_int,
    crtcs: *mut c_ulong,
    noutput: c_int,
    outputs: *mut c_ulong,
    nmode: c_int,
    modes: *mut XrrModeInfo,
}
#[repr(C)]
struct XrrCrtcInfo {
    timestamp: c_ulong,
    x: c_int,
    y: c_int,
    width: c_uint,
    height: c_uint,
    mode: c_ulong,
    rotation: u16,
    noutput: c_int,
    outputs: *mut c_ulong,
    rotations: u16,
    npossible: c_int,
    possible: *mut c_ulong,
}
#[repr(C)]
#[allow(dead_code)]
struct XrrOutputInfo {
    timestamp: c_ulong,
    crtc: c_ulong,
    name: *mut c_char,
    name_len: c_int,
    mm_width: c_ulong,
    mm_height: c_ulong,
    connection: u16,
    subpixel_order: u16,
    ncrtc: c_int,
    crtcs: *mut c_ulong,
    nclone: c_int,
    clones: *mut c_ulong,
    nmode: c_int,
    npreferred: c_int,
    modes: *mut c_ulong,
}

const XIM_PREEDIT_CALLBACKS: c_ulong = 0x0002;
const XIM_PREEDIT_NOTHING: c_ulong = 0x0008;
const XIM_STATUS_NOTHING: c_ulong = 0x0400;
const XIM_STATUS_NONE: c_ulong = 0x0800;
const X_BUFFER_OVERFLOW: c_int = -1;
const X_LOOKUP_CHARS: c_int = 2;
const X_LOOKUP_KEY_SYM: c_int = 3;
const X_LOOKUP_BOTH: c_int = 4;

fn parse_xft_dpi_str(s: &str) -> Option<f64> {
    for line in s.lines() {
        if let Some(rest) = line.trim().strip_prefix("Xft.dpi:")
            && let Ok(dpi) = rest.trim().parse::<f64>()
            && dpi.is_finite()
            && dpi > 0.0
        {
            return Some((dpi / 96.0).clamp(0.25, 8.0));
        }
    }
    None
}

/// Parses a freedesktop `_XSETTINGS_SETTINGS` binary property payload into a scale factor
/// (`dpi / 96.0`, clamped to `[0.25, 8.0]`), supporting both standard X11 numeric byte-order
/// markers (`0` = `LSBFirst`, `1` = `MSBFirst`) and ASCII (`b'l'`, `b'B'`) payloads with strict
/// bounds checking against malformed/truncated inputs.
///
/// Precedence:
/// 1. `Gdk/UnscaledDPI` (1024ths of a DPI) * `Gdk/WindowScalingFactor.unwrap_or(1)`
/// 2. `Xft/DPI` (1024ths of a DPI)
/// 3. `Gdk/WindowScalingFactor` (integer scale factor)
pub(super) fn parse_xsettings_dpi(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 12 {
        return None;
    }
    let le = match bytes[0] {
        0 | b'l' => true,
        1 | b'B' => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let slice: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(slice)
        } else {
            u16::from_be_bytes(slice)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let slice: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(slice)
        } else {
            u32::from_be_bytes(slice)
        })
    };
    let read_i32 = |off: usize| -> Option<i32> {
        let slice: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if le {
            i32::from_le_bytes(slice)
        } else {
            i32::from_be_bytes(slice)
        })
    };
    let n_settings = read_u32(8)? as usize;
    // Cap parsed entries to avoid spinning on corrupt huge counts; each setting is >= 12 bytes.
    let max_entries = ((bytes.len() - 12) / 12).min(4096);
    if n_settings > max_entries {
        return None;
    }
    let mut pos = 12usize;
    let mut unscaled_dpi: Option<i32> = None;
    let mut xft_dpi: Option<i32> = None;
    let mut window_scale_factor: Option<i32> = None;

    for _ in 0..n_settings {
        let setting_type = *bytes.get(pos)?;
        let name_len = usize::from(read_u16(pos.checked_add(2)?)?);
        let name_start = pos.checked_add(4)?;
        let name_end = name_start.checked_add(name_len)?;
        let name_bytes = bytes.get(name_start..name_end)?;
        let name_pad = (4 - (name_len & 3)) & 3;
        // Skip name padding + 4-byte last-change-serial.
        let val_off = name_end.checked_add(name_pad)?.checked_add(4)?;
        match setting_type {
            0 => {
                // XSETTINGS_TYPE_INT (4-byte signed integer)
                let val = read_i32(val_off)?;
                pos = val_off.checked_add(4)?;
                if val > 0 {
                    match name_bytes {
                        b"Gdk/UnscaledDPI" => unscaled_dpi = Some(val),
                        b"Xft/DPI" => xft_dpi = Some(val),
                        b"Gdk/WindowScalingFactor" => window_scale_factor = Some(val),
                        _ => {}
                    }
                }
            }
            1 => {
                // XSETTINGS_TYPE_STRING (u32 len + bytes + 4-byte pad)
                let str_len = read_u32(val_off)? as usize;
                let str_start = val_off.checked_add(4)?;
                let str_end = str_start.checked_add(str_len)?;
                let str_pad = (4 - (str_len & 3)) & 3;
                pos = str_end.checked_add(str_pad)?;
                if pos > bytes.len() {
                    return None;
                }
            }
            2 => {
                // XSETTINGS_TYPE_COLOR (4 x u16 = 8 bytes)
                pos = val_off.checked_add(8)?;
                if pos > bytes.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }

    if let Some(u) = unscaled_dpi {
        let factor = f64::from(window_scale_factor.unwrap_or(1).clamp(1, 8));
        let dpi = (f64::from(u) / 1024.0) * factor;
        return Some((dpi / 96.0).clamp(0.25, 8.0));
    }
    if let Some(x) = xft_dpi {
        let dpi = f64::from(x) / 1024.0;
        return Some((dpi / 96.0).clamp(0.25, 8.0));
    }
    window_scale_factor.map(|f| f64::from(f).clamp(0.25, 8.0))
}

/// Discovers the X11 desktop DPI scale via `_XSETTINGS_SETTINGS` (`Gdk/UnscaledDPI`, `Xft/DPI`)
/// -> `RESOURCE_MANAGER` (`Xft.dpi`) -> `1.0` fallback.
///
/// All server property queries route through bounded checked XCB calls so this helper never
/// blocks, leaks, or triggers Xlib's default error handler.
///
/// Intentionally does NOT infer UI scale from RandR EDID physical millimeter dimensions: unscaled
/// 27" 1440p / 14"–15.6" 1080p monitors and TV EDIDs report >96 physical DPI even when the desktop
/// runs at 1.0x, which would spuriously rescale or overflow an embedded host window.
fn discover_x11_dpi(
    dpy: Ptr,
    screen: c_int,
    root_win: c_ulong,
    atom_rm: c_ulong,
    xcb: Option<&XcbChecked>,
    intern: &impl Fn(&[u8]) -> c_ulong,
    rm_string: Option<unsafe extern "C" fn(Ptr) -> *const c_char>,
) -> f64 {
    const MAX_DPI_PROP_WORDS: u32 = 16384; // 64 KiB cap
    const XA_STRING: u32 = 31;

    if let Some(xcb) = xcb {
        // 1. `_XSETTINGS_SETTINGS` on `_XSETTINGS_S{screen}` selection owner.
        let sel_name = format!("_XSETTINGS_S{screen}\0");
        let sel_atom = intern(sel_name.as_bytes());
        let settings_atom = intern(b"_XSETTINGS_SETTINGS\0");
        if sel_atom != 0
            && settings_atom != 0
            && let Some(owner) = xcb.get_selection_owner(sel_atom as u32)
            && let Some(bytes) =
                xcb.get_property_bytes(owner, settings_atom as u32, 0, MAX_DPI_PROP_WORDS)
            && let Some(scale) = parse_xsettings_dpi(&bytes)
        {
            return scale;
        }
        // 2. `RESOURCE_MANAGER` (`Xft.dpi`) on root window via checked XCB.
        if atom_rm != 0
            && root_win != 0
            && let Some(bytes) = xcb.get_property_bytes(
                root_win as u32,
                atom_rm as u32,
                XA_STRING,
                MAX_DPI_PROP_WORDS,
            )
            && let Ok(text) = std::str::from_utf8(&bytes)
            && let Some(scale) = parse_xft_dpi_str(text)
        {
            return scale;
        }
    }
    // 2b. Fallback `XResourceManagerString` if XCB was unavailable or didn't return RESOURCE_MANAGER.
    if let Some(rm_fn) = rm_string {
        let rm = unsafe { rm_fn(dpy) };
        if !rm.is_null()
            && let Ok(text) = unsafe { CStr::from_ptr(rm) }.to_str()
            && let Some(scale) = parse_xft_dpi_str(text)
        {
            return scale;
        }
    }
    1.0
}

fn x11_key_to_keysym(key: NativeKey) -> c_ulong {
    match key {
        NativeKey::Enter => 0xFF0D,
        NativeKey::Escape => 0xFF1B,
        NativeKey::Backspace => 0xFF08,
        NativeKey::Delete => 0xFFFF,
        NativeKey::Insert => 0xFF63,
        NativeKey::Tab => 0xFF09,
        NativeKey::Left => 0xFF51,
        NativeKey::Up => 0xFF52,
        NativeKey::Right => 0xFF53,
        NativeKey::Down => 0xFF54,
        NativeKey::Home => 0xFF50,
        NativeKey::End => 0xFF57,
        NativeKey::PageUp => 0xFF55,
        NativeKey::PageDown => 0xFF56,
        NativeKey::Space => 0x0020,
        NativeKey::F(n @ 1..=12) => 0xFFBE + c_ulong::from(n - 1),
        NativeKey::F(_) => 0,
        NativeKey::Unknown(raw) => c_ulong::from(raw),
        NativeKey::Char(c) => {
            let u = c as u32;
            c_ulong::from(
                if (0x20..=0x7E).contains(&u) || (0xA0..=0xFF).contains(&u) {
                    u
                } else {
                    0x0100_0000 + u
                },
            )
        }
    }
}

/// Decodes key text bytes from `Xutf8LookupString` (UTF-8) or fallback `XLookupString` (ISO-8859-1),
/// stripping ASCII/Unicode control characters without silently dropping non-ASCII UTF-8 or Latin-1 text.
pub(super) fn decode_x11_key_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.chars().filter(|c| !c.is_control()).collect(),
        Err(_) => bytes
            .iter()
            .copied()
            .map(char::from)
            .filter(|c| !c.is_control())
            .collect(),
    }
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

/// Whether a new X11 window should request a 32-bit ARGB visual.
///
/// Only top-level windows (`parent == 0`) that explicitly request a translucent/frosted backdrop
/// (`argb32`) while a compositor is running (`has_cm`) should opt into a 32-bit ARGB visual.
/// Opaque top-level windows must stay on the screen's default visual so compositors such as
/// Mutter / GNOME / NVIDIA do not treat opaque surfaces as transparent.
#[inline]
const fn x11_want_argb32(parent: c_ulong, argb32: bool, has_cm: bool) -> bool {
    parent == 0 && argb32 && has_cm
}

const X11_CW_BACK_PIXEL: c_ulong = 1 << 1;
const X11_CW_BORDER_PIXEL: c_ulong = 1 << 3;
const X11_CW_BIT_GRAVITY: c_ulong = 1 << 4;
const X11_CW_COLORMAP: c_ulong = 1 << 13;
/// Mandatory `XCreateWindow` attribute mask (`0x201A`) when specifying an explicit visual/depth
/// that may differ from the parent, avoiding `BadMatch` from inherited border or colormap.
const X11_CREATE_WINDOW_ATTR_MASK: c_ulong =
    X11_CW_BACK_PIXEL | X11_CW_BORDER_PIXEL | X11_CW_BIT_GRAVITY | X11_CW_COLORMAP;
const _: () = assert!(X11_CREATE_WINDOW_ATTR_MASK == 0x201A);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbeddedVisualPolicy {
    /// Host parent has a standard 24-bit or 32-bit visual; inherit via `XCreateSimpleWindow`
    /// (`CopyFromParent`) and synchronize stored `(depth, visual)` to match the parent.
    InheritParent { depth: c_uint, visual: Ptr },
    /// Host parent uses a non-24/32 depth or reported a null visual; create the embedded child
    /// with an explicit 24-bit TrueColor visual + dedicated colormap.
    Explicit24BitTrueColor,
    /// Parent attributes could not be queried; keep the default `XCreateSimpleWindow` path.
    DefaultSimple,
}

fn select_embedded_visual_policy(parent_attrs: Option<(c_int, Ptr)>) -> EmbeddedVisualPolicy {
    match parent_attrs {
        Some((depth @ (24 | 32), visual)) if !visual.is_null() => {
            EmbeddedVisualPolicy::InheritParent {
                depth: depth as c_uint,
                visual,
            }
        }
        Some(_) => EmbeddedVisualPolicy::Explicit24BitTrueColor,
        None => EmbeddedVisualPolicy::DefaultSimple,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StandaloneVisualPolicy {
    /// Translucent standalone window: try an explicit 32-bit TrueColor ARGB visual first.
    WantArgb32,
    /// Opaque standalone window on a non-24/32-bit root display (e.g. 30-bit): create with
    /// an explicit 24-bit TrueColor visual + dedicated colormap so 8-bpc buffers stay valid.
    Explicit24BitTrueColor,
    /// Opaque standalone window on a standard 24-bit or 32-bit root display: inherit root.
    InheritRoot,
}

const fn select_standalone_visual_policy(
    want_argb32: bool,
    root_depth: c_uint,
) -> StandaloneVisualPolicy {
    if want_argb32 {
        StandaloneVisualPolicy::WantArgb32
    } else if matches!(root_depth, 24 | 32) {
        StandaloneVisualPolicy::InheritRoot
    } else {
        StandaloneVisualPolicy::Explicit24BitTrueColor
    }
}

const XEMBED_WINDOW_ACTIVATE: c_long = 1;
const XEMBED_WINDOW_DEACTIVATE: c_long = 2;
const XEMBED_REQUEST_FOCUS: c_long = 3;
const XEMBED_FOCUS_IN: c_long = 4;
const XEMBED_FOCUS_OUT: c_long = 5;

/// Encodes an XEmbed 0.5 `XEMBED_REQUEST_FOCUS` (opcode 3) `ClientMessage` for `parent`.
fn encode_xembed_request_focus(parent: u32, atom_xembed: u32, timestamp: u32) -> [u8; 32] {
    encode_xcb_client_message_32(
        parent,
        atom_xembed,
        [timestamp, XEMBED_REQUEST_FOCUS as u32, 0, 0, 0],
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum X11ClientMessageAction {
    CloseRequested,
    TakeFocus { timestamp: u32 },
    FocusChanged { focused: bool, timestamp: u32 },
    Ignore,
}

fn classify_x11_client_message(
    format: c_int,
    message_type: c_ulong,
    data: &[c_long; 5],
    atom_wm_protocols: c_ulong,
    atom_wm_delete: c_ulong,
    atom_wm_take_focus: c_ulong,
    atom_xembed: c_ulong,
) -> X11ClientMessageAction {
    if format != 32 {
        return X11ClientMessageAction::Ignore;
    }
    if atom_wm_protocols != 0 && message_type == atom_wm_protocols {
        let protocol = data[0] as c_ulong;
        if atom_wm_delete != 0 && protocol == atom_wm_delete {
            return X11ClientMessageAction::CloseRequested;
        }
        if atom_wm_take_focus != 0 && protocol == atom_wm_take_focus {
            return X11ClientMessageAction::TakeFocus {
                timestamp: data[1] as u32,
            };
        }
    } else if atom_xembed != 0 && message_type == atom_xembed {
        let timestamp = data[0] as u32;
        match data[1] {
            // Per XEmbed 0.5, only XEMBED_FOCUS_IN grants keyboard focus to the embedded
            // client; XEMBED_WINDOW_ACTIVATE merely signals top-level activation and must not
            // emit FocusChanged(true) (which would steal focus from host widgets).
            XEMBED_FOCUS_IN => {
                return X11ClientMessageAction::FocusChanged {
                    focused: true,
                    timestamp,
                };
            }
            XEMBED_WINDOW_DEACTIVATE | XEMBED_FOCUS_OUT => {
                return X11ClientMessageAction::FocusChanged {
                    focused: false,
                    timestamp,
                };
            }
            XEMBED_WINDOW_ACTIVATE => {}
            _ => {}
        }
    }
    X11ClientMessageAction::Ignore
}

type XErrorHandler = Option<unsafe extern "C" fn(Ptr, Ptr) -> c_int>;
static X11_FALLBACK_ERR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Serializes libX11 `XOpenIM` / `XCloseIM` across threads: libX11's internal XIM module mutates
/// a process-global `_XimXimList` via `realloc`/`free` without its own mutex even when
/// `XInitThreads()` is active.
static X11_XIM_LIFECYCLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

unsafe extern "C" fn x11_ignore_error(_dpy: Ptr, _err: Ptr) -> c_int {
    0
}

linux_symbols! {
    /// Process-lifetime `libXrandr.so.2` function table shared by refresh-rate and monitor queries.
    struct XrandrFns {
        optional get_res_cur:
            unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources = "XRRGetScreenResourcesCurrent";
        optional get_res:
            unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources = "XRRGetScreenResources";
        required free_res:
            unsafe extern "C" fn(*mut XrrScreenResources) = "XRRFreeScreenResources";
        required get_crtc:
            unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo = "XRRGetCrtcInfo";
        required free_crtc:
            unsafe extern "C" fn(*mut XrrCrtcInfo) = "XRRFreeCrtcInfo";
        optional get_out:
            unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrOutputInfo = "XRRGetOutputInfo";
        optional free_out:
            unsafe extern "C" fn(*mut XrrOutputInfo) = "XRRFreeOutputInfo";
        optional get_primary:
            unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong = "XRRGetOutputPrimary";
        optional query_extension:
            unsafe extern "C" fn(Ptr, *mut c_int, *mut c_int) -> c_int = "XRRQueryExtension";
        optional select_input:
            unsafe extern "C" fn(Ptr, c_ulong, c_int) = "XRRSelectInput";
    }
}

static XRANDR_FNS: std::sync::OnceLock<Option<XrandrFns>> = std::sync::OnceLock::new();

fn xrandr_fns() -> Option<&'static XrandrFns> {
    XRANDR_FNS
        .get_or_init(|| {
            // Never `dlclose` `libXrandr.so.2`: XRR calls register extension close hooks on the
            // Xlib `Display`, and unloading the library before `XCloseDisplay` crashes the host.
            let lib = unsafe { dlopen(c"libXrandr.so.2".as_ptr(), 1) };
            if lib.is_null() {
                return None;
            }
            unsafe { XrandrFns::load(lib) }.ok()
        })
        .as_ref()
}

fn xrandr_screen_resources(fns: &XrandrFns, dpy: Ptr, root: c_ulong) -> *mut XrrScreenResources {
    let res = fns
        .get_res_cur
        .map_or(null_mut(), |f| unsafe { f(dpy, root) });
    if res.is_null() {
        fns.get_res.map_or(null_mut(), |f| unsafe { f(dpy, root) })
    } else {
        res
    }
}

/// Active XRandR CRTC desktop geometry `(x, y, width, height)` paired with its refresh rate (Hz).
type X11CrtcRefresh = ((i32, i32, u32, u32), f64);

fn query_xrandr_crtcs(dpy: Ptr, root: c_ulong) -> Vec<X11CrtcRefresh> {
    let mut out = Vec::new();
    let Some(fns) = xrandr_fns() else {
        return out;
    };
    let res = xrandr_screen_resources(fns, dpy, root);
    if !res.is_null() {
        unsafe {
            let crtcs = if (*res).ncrtc > 0 && !(*res).crtcs.is_null() {
                std::slice::from_raw_parts((*res).crtcs, (*res).ncrtc as usize)
            } else {
                &[]
            };
            let modes = if (*res).nmode > 0 && !(*res).modes.is_null() {
                std::slice::from_raw_parts((*res).modes, (*res).nmode as usize)
            } else {
                &[]
            };
            for &crtc in crtcs {
                let ci = (fns.get_crtc)(dpy, res, crtc);
                if !ci.is_null() {
                    let (mode_id, rect, active) = (
                        (*ci).mode,
                        ((*ci).x, (*ci).y, (*ci).width, (*ci).height),
                        (*ci).mode != 0 && (*ci).width > 0 && (*ci).height > 0,
                    );
                    (fns.free_crtc)(ci);
                    if active
                        && let Some(m) = modes.iter().find(|m| m.id == mode_id)
                        && m.h_total > 0
                        && m.v_total > 0
                        && m.dot_clock > 0
                    {
                        let mut rate =
                            (m.dot_clock as f64) / ((m.h_total as f64) * (m.v_total as f64));
                        if (m.mode_flags & 0x10) != 0 {
                            rate *= 2.0;
                        }
                        if (m.mode_flags & 0x20) != 0 {
                            rate *= 0.5;
                        }
                        if rate.is_finite() && (20.0..=1000.0).contains(&rate) {
                            out.push((rect, rate));
                        }
                    }
                }
            }
            (fns.free_res)(res);
        }
    }
    out
}

/// Picks the refresh rate of the CRTC with the largest overlap with `win_rect` (or the nearest
/// CRTC center when off-screen, falling back to the first active CRTC).
pub(super) fn pick_x11_crtc_refresh_hz(
    crtcs: &[X11CrtcRefresh],
    win_rect: (i32, i32, u32, u32),
) -> Option<f64> {
    if crtcs.is_empty() {
        return None;
    }
    let wx0 = i64::from(win_rect.0);
    let wy0 = i64::from(win_rect.1);
    let wx1 = wx0.saturating_add(i64::from(win_rect.2.max(1)));
    let wy1 = wy0.saturating_add(i64::from(win_rect.3.max(1)));
    let wcx = wx0 + (wx1 - wx0) / 2;
    let wcy = wy0 + (wy1 - wy0) / 2;

    let mut best_overlap: Option<(i64, f64)> = None;
    let mut best_dist: Option<(i128, f64)> = None;
    for &((cx, cy, cw, ch), hz) in crtcs {
        let cx0 = i64::from(cx);
        let cy0 = i64::from(cy);
        let cx1 = cx0.saturating_add(i64::from(cw));
        let cy1 = cy0.saturating_add(i64::from(ch));
        let ox = (wx1.min(cx1) - wx0.max(cx0)).max(0);
        let oy = (wy1.min(cy1) - wy0.max(cy0)).max(0);
        let area = ox.saturating_mul(oy);
        if area > 0 && best_overlap.is_none_or(|(best_area, _)| area > best_area) {
            best_overlap = Some((area, hz));
        }
        let ccx = cx0 + (cx1 - cx0) / 2;
        let ccy = cy0 + (cy1 - cy0) / 2;
        let dx = i128::from(wcx - ccx);
        let dy = i128::from(wcy - ccy);
        let dist_sq = dx * dx + dy * dy;
        if best_dist.is_none_or(|(best_d, _)| dist_sq < best_d) {
            best_dist = Some((dist_sq, hz));
        }
    }
    best_overlap
        .map(|(_, hz)| hz)
        .or_else(|| best_dist.map(|(_, hz)| hz))
        .or_else(|| crtcs.first().map(|&(_, hz)| hz))
}

fn xrandr_event_base(dpy: Ptr, root: c_ulong) -> Option<c_int> {
    let fns = xrandr_fns()?;
    let query = fns.query_extension?;
    let mut ev_base: c_int = 0;
    let mut err_base: c_int = 0;
    // SAFETY: `dpy` is a live Xlib `Display`; output pointers are valid stack locals.
    if unsafe { query(dpy, &mut ev_base, &mut err_base) } == 0 {
        return None;
    }
    if let Some(select) = fns.select_input
        && root != 0
    {
        // `RRScreenChangeNotifyMask == 1` delivers `ev_base + 0` on live display-mode/output changes.
        unsafe { select(dpy, root, 1) };
    }
    Some(ev_base)
}

struct X11Monitor {
    name: String,
    rect: (i32, i32, u32, u32),
    primary: bool,
}
fn query_xrandr_monitors(dpy: Ptr, root: c_ulong) -> Vec<X11Monitor> {
    let mut out = Vec::new();
    let Some(fns) = xrandr_fns() else {
        return out;
    };
    let (Some(go), Some(fo)) = (fns.get_out, fns.free_out) else {
        return out;
    };
    let res = xrandr_screen_resources(fns, dpy, root);
    if res.is_null() {
        return out;
    }
    let primary = fns.get_primary.map_or(0, |f| unsafe { f(dpy, root) });
    unsafe {
        let outputs = if (*res).noutput > 0 && !(*res).outputs.is_null() {
            std::slice::from_raw_parts((*res).outputs, (*res).noutput as usize)
        } else {
            &[]
        };
        for &oid in outputs {
            let oi = go(dpy, res, oid);
            if oi.is_null() {
                continue;
            }
            if (*oi).crtc != 0 && (*oi).connection == 0 {
                let name = if !(*oi).name.is_null() && (*oi).name_len > 0 {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        (*oi).name.cast::<u8>(),
                        (*oi).name_len as usize,
                    ))
                    .into_owned()
                } else {
                    String::new()
                };
                let ci = (fns.get_crtc)(dpy, res, (*oi).crtc);
                if !ci.is_null() {
                    if (*ci).width > 0 && (*ci).height > 0 {
                        out.push(X11Monitor {
                            name,
                            rect: ((*ci).x, (*ci).y, (*ci).width, (*ci).height),
                            primary: oid == primary,
                        });
                    }
                    (fns.free_crtc)(ci);
                }
            }
            fo(oi);
        }
        (fns.free_res)(res);
    }
    out
}

pub(super) fn dock_outputs() -> Vec<String> {
    if std::env::var_os("DISPLAY").is_none() {
        return Vec::new();
    }
    let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 1) };
    if lib.is_null() {
        return Vec::new();
    }
    let Ok(fns) = (unsafe { XlibFns::load(lib) }) else {
        unsafe { dlclose(lib) };
        return Vec::new();
    };
    let dpy = unsafe { (fns.open_dpy)(null()) };
    if dpy.is_null() {
        unsafe { dlclose(lib) };
        return Vec::new();
    }
    let root = unsafe { (fns.default_root)(dpy) };
    let mut names = Vec::new();
    for m in query_xrandr_monitors(dpy, root) {
        if !m.name.is_empty() && !names.contains(&m.name) {
            names.push(m.name);
        }
    }
    unsafe {
        (fns.close_dpy)(dpy);
        dlclose(lib);
    }
    names
}

fn wm_supports_atom(
    dpy: Ptr,
    root_win: c_ulong,
    get_win_prop: Option<XGetWindowPropertyFn>,
    xfree: Option<unsafe extern "C" fn(Ptr) -> c_int>,
    atom_net_supported: c_ulong,
    target_atom: c_ulong,
) -> bool {
    if dpy.is_null() || root_win == 0 || atom_net_supported == 0 || target_atom == 0 {
        return false;
    }
    let (Some(gwp), Some(xf)) = (get_win_prop, xfree) else {
        return false;
    };
    let (mut ty, mut fmt, mut n, mut after, mut prop) = (0, 0, 0, 0, null_mut());
    let mut supported = false;
    if unsafe {
        gwp(
            dpy,
            root_win,
            atom_net_supported,
            0,
            4096,
            0,
            4,
            &mut ty,
            &mut fmt,
            &mut n,
            &mut after,
            &mut prop,
        )
    } == 0
        && !prop.is_null()
    {
        if fmt == 32 && n > 0 {
            supported = unsafe { std::slice::from_raw_parts(prop.cast::<c_ulong>(), n as usize) }
                .contains(&target_atom);
        }
        unsafe { xf(prop.cast()) };
    }
    supported
}

fn set_fallback_position_hints(
    dpy: Ptr,
    win: c_ulong,
    set_wm_normal_hints: Option<unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints)>,
    (x, y, w, h): (i32, i32, u32, u32),
) {
    let Some(snh) = set_wm_normal_hints else {
        return;
    };
    let cw = w.min(i32::MAX as u32) as c_int;
    let ch = h.min(i32::MAX as u32) as c_int;
    let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
    // USPosition | PPosition | PMinSize | PMaxSize so tiling WMs float and honor exact strip size.
    hints.flags = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 5);
    (hints.x, hints.y, hints.width, hints.height) = (x, y, cw, ch);
    (hints.min_w, hints.min_h, hints.max_w, hints.max_h) = (cw, ch, cw, ch);
    unsafe { snh(dpy, win, &mut hints) };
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

pub(super) fn decode_x11_clipboard_bytes(
    actual_type: c_ulong,
    actual_fmt: c_int,
    bytes: &[u8],
    atoms: X11ClipboardAtoms,
) -> ClipboardReadResult {
    if actual_fmt != 8 || actual_type == 0 {
        return ClipboardReadResult::Ready(None);
    }
    if bytes.is_empty() {
        return ClipboardReadResult::Ready(None);
    }
    if (atoms.utf8_string != 0 && actual_type == atoms.utf8_string)
        || (atoms.text_plain_utf8 != 0 && actual_type == atoms.text_plain_utf8)
    {
        match String::from_utf8(bytes.to_vec()) {
            Ok(s) => ClipboardReadResult::Ready(Some(s)),
            Err(_) => ClipboardReadResult::Failed,
        }
    } else if atoms.string != 0 && actual_type == atoms.string {
        ClipboardReadResult::Ready(Some(bytes.iter().copied().map(char::from).collect()))
    } else {
        ClipboardReadResult::Ready(None)
    }
}

pub(super) struct IncrAssembler {
    buf: Vec<u8>,
    actual_type: Option<c_ulong>,
    atoms: X11ClipboardAtoms,
}

impl IncrAssembler {
    pub(super) fn new(atoms: X11ClipboardAtoms) -> Self {
        Self {
            buf: Vec::new(),
            actual_type: None,
            atoms,
        }
    }
    pub(super) fn push_chunk(
        &mut self,
        actual_type: c_ulong,
        actual_fmt: c_int,
        chunk: &[u8],
    ) -> Result<bool, ()> {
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
    pub(super) fn finish(self) -> ClipboardReadResult {
        let Some(ty) = self.actual_type else {
            return ClipboardReadResult::Ready(None);
        };
        decode_x11_clipboard_bytes(ty, 8, &self.buf, self.atoms)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct X11ClipboardImageAtoms {
    pub(super) image_png: u32,
    pub(super) targets: u32,
    pub(super) atom: u32,
    pub(super) incr: u32,
}

/// Parses an X11 `TARGETS` selection property (`ATOM` array, 32-bit format) into atom IDs.
pub(super) fn parse_x11_targets(
    actual_type: u32,
    actual_fmt: u8,
    bytes: &[u8],
    atoms: X11ClipboardImageAtoms,
) -> Option<Vec<u32>> {
    if actual_fmt != 32 || actual_type == 0 || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let valid_type = (atoms.atom != 0 && actual_type == atoms.atom)
        || (atoms.targets != 0 && actual_type == atoms.targets);
    if !valid_type {
        return None;
    }
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes)
            .collect(),
    )
}

/// Pure, bounded ICCCM `INCR` chunk assembler for binary X11 clipboard images (`image/png`).
#[derive(Debug)]
pub(super) struct ImageIncrAssembler {
    buf: Vec<u8>,
    expected_type: u32,
    max_bytes: usize,
}

impl ImageIncrAssembler {
    pub(super) fn new(expected_type: u32, max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            expected_type,
            max_bytes,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.buf.len()
    }

    pub(super) fn check_size_hint(
        &self,
        hint_bytes: usize,
    ) -> Result<(), morf_core::ClipboardImageOutcome> {
        if hint_bytes > self.max_bytes {
            Err(morf_core::ClipboardImageOutcome::Oversized {
                limit_bytes: self.max_bytes,
            })
        } else {
            Ok(())
        }
    }

    pub(super) fn push_chunk(
        &mut self,
        actual_type: u32,
        actual_fmt: u8,
        chunk: &[u8],
    ) -> Result<bool, morf_core::ClipboardImageOutcome> {
        use morf_core::ClipboardImageOutcome;
        // Validate property existence, 8-bit format, and expected target type BEFORE treating a
        // zero-length reply as ICCCM `INCR` EOF so missing properties or wrong-type empty chunks
        // can never silently terminate the stream and return truncated PNG bytes.
        if actual_type == 0 {
            return Err(ClipboardImageOutcome::Failed(
                "X11 INCR image property missing before transfer completed".into(),
            ));
        }
        if actual_fmt != 8 {
            return Err(ClipboardImageOutcome::Failed(
                "X11 INCR image chunk had non-8-bit format".into(),
            ));
        }
        if actual_type != self.expected_type {
            return Err(if self.buf.is_empty() {
                ClipboardImageOutcome::Unsupported
            } else {
                ClipboardImageOutcome::Failed(
                    "X11 INCR image property type changed mid-transfer".into(),
                )
            });
        }
        if chunk.is_empty() {
            return Ok(false);
        }
        if self.buf.len().saturating_add(chunk.len()) > self.max_bytes {
            return Err(ClipboardImageOutcome::Oversized {
                limit_bytes: self.max_bytes,
            });
        }
        self.buf.extend_from_slice(chunk);
        Ok(true)
    }

    pub(super) fn finish(self) -> morf_core::ClipboardImageOutcome {
        use morf_core::{ClipboardImage, ClipboardImageOutcome};
        if self.buf.is_empty() {
            ClipboardImageOutcome::Empty
        } else {
            ClipboardImageOutcome::Image(ClipboardImage::Png(self.buf))
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbVoidCookie {
    sequence: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbGetGeometryCookie {
    sequence: u32,
}

#[repr(C)]
struct XcbGetGeometryReply {
    response_type: u8,
    depth: u8,
    sequence: u16,
    length: u32,
    root: u32,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    border_width: u16,
    pad0: [u8; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbGetPropertyCookie {
    sequence: u32,
}

#[repr(C)]
struct XcbGetPropertyReply {
    response_type: u8,
    format: u8,
    sequence: u16,
    length: u32,
    ty: u32,
    bytes_after: u32,
    value_len: u32,
    pad0: [u8; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbGetWindowAttributesCookie {
    sequence: u32,
}

#[repr(C)]
struct XcbGetWindowAttributesReply {
    response_type: u8,
    backing_store: u8,
    sequence: u16,
    length: u32,
    visual: u32,
    class: u16,
    bit_gravity: u8,
    win_gravity: u8,
    backing_planes: u32,
    backing_pixel: u32,
    save_under: u8,
    map_is_installed: u8,
    map_state: u8,
    override_redirect: u8,
    colormap: u32,
    all_event_masks: u32,
    your_event_mask: u32,
    do_not_propagate_mask: u16,
    pad0: [u8; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbGetSelectionOwnerCookie {
    sequence: u32,
}

#[repr(C)]
struct XcbGetSelectionOwnerReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    owner: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbQueryTreeCookie {
    sequence: u32,
}

#[repr(C)]
struct XcbQueryTreeReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    root: u32,
    parent: u32,
    children_len: u16,
    pad1: [u8; 14],
}

const XCB_CW_BACK_PIXEL: u32 = 1 << 1;
const XCB_CW_BORDER_PIXEL: u32 = 1 << 3;
const XCB_CW_BIT_GRAVITY: u32 = 1 << 4;
const XCB_CW_OVERRIDE_REDIRECT: u32 = 1 << 9;
const XCB_CW_EVENT_MASK: u32 = 1 << 11;
const XCB_CW_COLORMAP: u32 = 1 << 13;

linux_symbols! {
    struct X11XcbFns {
        required get_conn: unsafe extern "C" fn(Ptr) -> Ptr = "XGetXCBConnection";
    }
}

linux_symbols! {
    struct XcbCoreFns {
        required request_check:
            unsafe extern "C" fn(Ptr, XcbVoidCookie) -> Ptr = "xcb_request_check";
        required generate_id: unsafe extern "C" fn(Ptr) -> u32 = "xcb_generate_id";
        required change_property_checked:
            unsafe extern "C" fn(Ptr, u8, u32, u32, u32, u8, u32, *const c_void) -> XcbVoidCookie =
            "xcb_change_property_checked";
        required delete_property_checked:
            unsafe extern "C" fn(Ptr, u32, u32) -> XcbVoidCookie = "xcb_delete_property_checked";
        required change_window_attributes_checked:
            unsafe extern "C" fn(Ptr, u32, u32, *const c_void) -> XcbVoidCookie =
            "xcb_change_window_attributes_checked";
        required send_event_checked:
            unsafe extern "C" fn(Ptr, u8, u32, u32, *const c_char) -> XcbVoidCookie =
            "xcb_send_event_checked";
        required set_input_focus_checked:
            unsafe extern "C" fn(Ptr, u8, u32, u32) -> XcbVoidCookie = "xcb_set_input_focus_checked";
        required get_property:
            unsafe extern "C" fn(Ptr, u8, u32, u32, u32, u32, u32) -> XcbGetPropertyCookie =
            "xcb_get_property";
        required get_property_reply:
            unsafe extern "C" fn(Ptr, XcbGetPropertyCookie, *mut Ptr) -> *mut XcbGetPropertyReply =
            "xcb_get_property_reply";
        required get_property_value:
            unsafe extern "C" fn(*const XcbGetPropertyReply) -> *const c_void =
            "xcb_get_property_value";
        optional get_geometry:
            unsafe extern "C" fn(Ptr, u32) -> XcbGetGeometryCookie = "xcb_get_geometry";
        optional get_geometry_reply:
            unsafe extern "C" fn(Ptr, XcbGetGeometryCookie, *mut Ptr) -> *mut XcbGetGeometryReply =
            "xcb_get_geometry_reply";
        optional get_window_attributes:
            unsafe extern "C" fn(Ptr, u32) -> XcbGetWindowAttributesCookie =
            "xcb_get_window_attributes";
        optional get_window_attributes_reply:
            unsafe extern "C" fn(
                Ptr,
                XcbGetWindowAttributesCookie,
                *mut Ptr,
            ) -> *mut XcbGetWindowAttributesReply = "xcb_get_window_attributes_reply";
        optional get_selection_owner:
            unsafe extern "C" fn(Ptr, u32) -> XcbGetSelectionOwnerCookie =
            "xcb_get_selection_owner";
        optional get_selection_owner_reply:
            unsafe extern "C" fn(
                Ptr,
                XcbGetSelectionOwnerCookie,
                *mut Ptr,
            ) -> *mut XcbGetSelectionOwnerReply = "xcb_get_selection_owner_reply";
        optional query_tree:
            unsafe extern "C" fn(Ptr, u32) -> XcbQueryTreeCookie = "xcb_query_tree";
        optional query_tree_reply:
            unsafe extern "C" fn(Ptr, XcbQueryTreeCookie, *mut Ptr) -> *mut XcbQueryTreeReply =
            "xcb_query_tree_reply";
        optional create_window_checked:
            unsafe extern "C" fn(
                Ptr,
                u8,
                u32,
                u32,
                i16,
                i16,
                u16,
                u16,
                u16,
                u16,
                u32,
                u32,
                *const c_void,
            ) -> XcbVoidCookie = "xcb_create_window_checked";
        optional map_window_checked:
            unsafe extern "C" fn(Ptr, u32) -> XcbVoidCookie = "xcb_map_window_checked";
        optional destroy_window_checked:
            unsafe extern "C" fn(Ptr, u32) -> XcbVoidCookie = "xcb_destroy_window_checked";
    }
}

linux_symbols! {
    struct XcbShmFns {
        optional shm_attach_checked:
            unsafe extern "C" fn(Ptr, u32, u32, u8) -> XcbVoidCookie = "xcb_shm_attach_checked";
        optional shm_detach_checked:
            unsafe extern "C" fn(Ptr, u32) -> XcbVoidCookie = "xcb_shm_detach_checked";
    }
}

/// Process-wide cached `libX11-xcb` / `libxcb` / `libxcb-shm` symbol table.
///
/// Loaded once via `OnceLock` so repeated X11 window opens never increment `dlopen` refcounts.
struct XcbFns {
    get_conn: unsafe extern "C" fn(Ptr) -> Ptr,
    core: XcbCoreFns,
    shm: Option<XcbShmFns>,
}

impl XcbFns {
    fn load() -> Option<Self> {
        let x11_xcb = unsafe { dlopen(c"libX11-xcb.so.1".as_ptr(), 1) };
        if x11_xcb.is_null() {
            return None;
        }
        let get_conn = unsafe { X11XcbFns::load(x11_xcb) }.ok()?.get_conn;
        let xcb = unsafe { dlopen(c"libxcb.so.1".as_ptr(), 1) };
        if xcb.is_null() {
            return None;
        }
        let core = unsafe { XcbCoreFns::load(xcb) }.ok()?;
        let xcb_shm = unsafe { dlopen(c"libxcb-shm.so.0".as_ptr(), 1) };
        let shm = (!xcb_shm.is_null())
            .then(|| unsafe { XcbShmFns::load(xcb_shm) }.ok())
            .flatten();
        Some(Self {
            get_conn,
            core,
            shm,
        })
    }
}

static XCB_FNS: std::sync::OnceLock<Option<XcbFns>> = std::sync::OnceLock::new();

struct XcbAllocation<T>(std::ptr::NonNull<T>);
impl<T> Drop for XcbAllocation<T> {
    fn drop(&mut self) {
        unsafe { free(self.0.as_ptr().cast()) };
    }
}
impl<T> std::ops::Deref for XcbAllocation<T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { self.0.as_ref() }
    }
}

const HOST_RESIZE_ECHO_WINDOW: std::time::Duration = std::time::Duration::from_millis(300);

fn resize_echo_remaining(
    now: std::time::Instant,
    target: Option<std::time::Instant>,
    superseded: Option<std::time::Instant>,
) -> u32 {
    target.zip(superseded).map_or(0, |(target, last)| {
        super::ceil_ms(
            HOST_RESIZE_ECHO_WINDOW.saturating_sub(now.saturating_duration_since(target.min(last))),
        )
    })
}

/// Checked XCB request dispatcher over an existing Xlib `Display*` (`XGetXCBConnection`).
///
/// Crucially, we NEVER call `XSetEventQueueOwner(..., XCBOwnsEventQueue)` — Xlib keeps event
/// queue ownership so XIM (`XFilterEvent`) and XEmbed (`FocusIn` / `ClientMessage`) continue
/// working identically, while fallible requests check their per-request XCB cookies directly
/// without ever mutating the process-global `XSetErrorHandler`.
struct XcbChecked {
    conn: Ptr,
    fns: &'static XcbFns,
}

impl XcbChecked {
    // XCB returns separate malloc-owned reply and error allocations.
    unsafe fn reply<T, C>(
        &self,
        cookie: C,
        read: unsafe extern "C" fn(Ptr, C, *mut Ptr) -> *mut T,
    ) -> Option<XcbAllocation<T>> {
        let mut err = null_mut();
        let reply = std::ptr::NonNull::new(unsafe { read(self.conn, cookie, &raw mut err) })
            .map(XcbAllocation);
        if let Some(error) = std::ptr::NonNull::new(err) {
            drop(XcbAllocation(error));
            return None;
        }
        reply
    }

    fn load(dpy: Ptr) -> Option<Self> {
        let fns = XCB_FNS.get_or_init(XcbFns::load).as_ref()?;
        let conn = unsafe { (fns.get_conn)(dpy) };
        if conn.is_null() {
            return None;
        }
        Some(Self { conn, fns })
    }

    fn check(&self, cookie: XcbVoidCookie) -> bool {
        let err = unsafe { (self.fns.core.request_check)(self.conn, cookie) };
        if err.is_null() {
            true
        } else {
            unsafe { free(err) };
            false
        }
    }

    fn replace_property_u32_checked(
        &self,
        window: u32,
        property: u32,
        ty: u32,
        values: &[u32],
    ) -> bool {
        let cookie = unsafe {
            (self.fns.core.change_property_checked)(
                self.conn,
                0, // PropModeReplace
                window,
                property,
                ty,
                32,
                values.len() as u32,
                values.as_ptr().cast(),
            )
        };
        self.check(cookie)
    }

    fn replace_property_bytes_checked(
        &self,
        window: u32,
        property: u32,
        ty: u32,
        bytes: &[u8],
    ) -> bool {
        let cookie = unsafe {
            (self.fns.core.change_property_checked)(
                self.conn,
                0, // PropModeReplace
                window,
                property,
                ty,
                8,
                bytes.len() as u32,
                bytes.as_ptr().cast(),
            )
        };
        self.check(cookie)
    }

    fn send_event_checked(
        &self,
        propagate: bool,
        destination: u32,
        event_mask: u32,
        event_wire: &[u8; 32],
    ) -> bool {
        let cookie = unsafe {
            (self.fns.core.send_event_checked)(
                self.conn,
                u8::from(propagate),
                destination,
                event_mask,
                event_wire.as_ptr().cast(),
            )
        };
        self.check(cookie)
    }

    fn set_input_focus_checked(&self, revert_to: u8, focus: u32, time: u32) -> bool {
        let cookie =
            unsafe { (self.fns.core.set_input_focus_checked)(self.conn, revert_to, focus, time) };
        self.check(cookie)
    }

    fn delete_property_checked(&self, window: u32, property: u32) -> bool {
        let cookie =
            unsafe { (self.fns.core.delete_property_checked)(self.conn, window, property) };
        self.check(cookie)
    }

    fn change_window_attributes_checked(
        &self,
        window: u32,
        value_mask: u32,
        values: &[u32],
    ) -> bool {
        // SAFETY: `self.conn` is a live XCB connection and `values` matches `value_mask`.
        let cookie = unsafe {
            (self.fns.core.change_window_attributes_checked)(
                self.conn,
                window,
                value_mask,
                values.as_ptr().cast(),
            )
        };
        self.check(cookie)
    }

    fn select_input_checked(&self, window: u32, event_mask: u32) -> bool {
        self.change_window_attributes_checked(window, XCB_CW_EVENT_MASK, &[event_mask])
    }

    fn has_property(&self, window: u32, property: u32) -> bool {
        let cookie =
            unsafe { (self.fns.core.get_property)(self.conn, 0, window, property, 0, 0, 4) };
        let Some(reply) = (unsafe { self.reply(cookie, self.fns.core.get_property_reply) }) else {
            return false;
        };
        reply.ty != 0 && reply.value_len > 0
    }

    fn get_geometry(&self, drawable: u32) -> Option<(u32, u32)> {
        self.get_geometry_with_depth(drawable)
            .map(|(_, w, h)| (w, h))
    }

    fn get_geometry_with_depth(&self, drawable: u32) -> Option<(u8, u32, u32)> {
        let (gg, ggr) = (
            self.fns.core.get_geometry?,
            self.fns.core.get_geometry_reply?,
        );
        // SAFETY: `self.conn` is a live XCB connection; `err` and `reply` are freed via `free`.
        let cookie = unsafe { gg(self.conn, drawable) };
        let reply = unsafe { self.reply(cookie, ggr) }?;
        (reply.width > 0 && reply.height > 0).then_some((
            reply.depth,
            reply.width.into(),
            reply.height.into(),
        ))
    }

    fn get_window_attributes_visual(&self, window: u32) -> Option<u32> {
        let (gwa, gwar) = (
            self.fns.core.get_window_attributes?,
            self.fns.core.get_window_attributes_reply?,
        );
        // SAFETY: `self.conn` is a live XCB connection; `err` and `reply` are freed via `free`.
        let cookie = unsafe { gwa(self.conn, window) };
        let reply = unsafe { self.reply(cookie, gwar) }?;
        Some(reply.visual)
    }

    fn get_selection_owner(&self, selection: u32) -> Option<u32> {
        let (gso, gsor) = (
            self.fns.core.get_selection_owner?,
            self.fns.core.get_selection_owner_reply?,
        );
        // SAFETY: `self.conn` is a live XCB connection; `err` and `reply` are freed via `free`.
        let cookie = unsafe { gso(self.conn, selection) };
        let reply = unsafe { self.reply(cookie, gsor) }?;
        let owner = reply.owner;
        (owner != 0).then_some(owner)
    }

    fn get_property_bytes(
        &self,
        window: u32,
        property: u32,
        ty: u32,
        long_length: u32,
    ) -> Option<Vec<u8>> {
        // SAFETY: `self.conn` is a live XCB connection; `err` and `reply` are freed via `free`.
        let cookie = unsafe {
            (self.fns.core.get_property)(self.conn, 0, window, property, ty, 0, long_length)
        };
        let reply = unsafe { self.reply(cookie, self.fns.core.get_property_reply) }?;
        unsafe {
            let r = &*reply;
            let ty_ok = if ty == 0 { r.ty != 0 } else { r.ty == ty };
            if ty_ok && r.format == 8 && r.value_len > 0 {
                let ptr = (self.fns.core.get_property_value)(reply.0.as_ptr()).cast::<u8>();
                if ptr.is_null() {
                    None
                } else {
                    Some(std::slice::from_raw_parts(ptr, r.value_len as usize).to_vec())
                }
            } else {
                None
            }
        }
    }

    fn query_tree_parent(&self, window: u32) -> Option<(u32, u32)> {
        let (qt, qtr) = (self.fns.core.query_tree?, self.fns.core.query_tree_reply?);
        // SAFETY: `self.conn` is a live XCB connection; `err` and `reply` are freed via `free`.
        let cookie = unsafe { qt(self.conn, window) };
        let reply = unsafe { self.reply(cookie, qtr) }?;
        Some((reply.root, reply.parent))
    }

    #[allow(clippy::too_many_arguments)]
    fn create_window_checked(
        &self,
        depth: u8,
        parent: u32,
        x: i16,
        y: i16,
        w: u16,
        h: u16,
        visual: u32,
        value_mask: u32,
        values: &[u32],
    ) -> Option<u32> {
        let create = self.fns.core.create_window_checked?;
        let wid = unsafe { (self.fns.core.generate_id)(self.conn) };
        if wid == 0 {
            return None;
        }
        // SAFETY: `self.conn` is a live XCB connection; `values` matches `value_mask` bit count.
        let cookie = unsafe {
            create(
                self.conn,
                depth,
                wid,
                parent,
                x,
                y,
                w,
                h,
                0,
                1, // XCB_WINDOW_CLASS_INPUT_OUTPUT
                visual,
                value_mask,
                values.as_ptr().cast(),
            )
        };
        self.check(cookie).then_some(wid)
    }

    fn map_window_checked(&self, window: u32) -> bool {
        let Some(map_win) = self.fns.core.map_window_checked else {
            return false;
        };
        // SAFETY: `self.conn` is a live XCB connection.
        let cookie = unsafe { map_win(self.conn, window) };
        self.check(cookie)
    }

    fn destroy_window_checked(&self, window: u32) -> bool {
        let Some(destroy_win) = self.fns.core.destroy_window_checked else {
            return false;
        };
        // SAFETY: `self.conn` is a live XCB connection.
        let cookie = unsafe { destroy_win(self.conn, window) };
        self.check(cookie)
    }

    fn get_property_u32_vec(
        &self,
        window: u32,
        property: u32,
        ty: u32,
        long_length: u32,
    ) -> Option<Vec<u32>> {
        let cookie = unsafe {
            (self.fns.core.get_property)(self.conn, 0, window, property, ty, 0, long_length)
        };
        let reply = unsafe { self.reply(cookie, self.fns.core.get_property_reply) }?;
        unsafe {
            let r = &*reply;
            if r.ty == ty && r.format == 32 && r.value_len > 0 {
                let ptr = (self.fns.core.get_property_value)(reply.0.as_ptr()).cast::<u32>();
                if ptr.is_null() {
                    None
                } else {
                    Some(std::slice::from_raw_parts(ptr, r.value_len as usize).to_vec())
                }
            } else {
                None
            }
        }
    }

    fn shm_attach_checked(&self, shmid: u32, read_only: bool) -> Option<u32> {
        let attach = self.fns.shm.as_ref()?.shm_attach_checked?;
        let seg = unsafe { (self.fns.core.generate_id)(self.conn) };
        if seg == 0 {
            return None;
        }
        let cookie = unsafe { attach(self.conn, seg, shmid, u8::from(read_only)) };
        self.check(cookie).then_some(seg)
    }

    fn shm_detach_checked(&self, seg: u32) -> bool {
        let Some(detach) = self.fns.shm.as_ref().and_then(|s| s.shm_detach_checked) else {
            return false;
        };
        let cookie = unsafe { detach(self.conn, seg) };
        self.check(cookie)
    }
}

/// Encodes an X11 wire-format `SelectionNotify` event (32 bytes, native endian) for `xcb_send_event_checked`.
pub(super) fn encode_xcb_selection_notify(
    time: u32,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = 31; // SelectionNotify
    buf[4..8].copy_from_slice(&time.to_ne_bytes());
    buf[8..12].copy_from_slice(&requestor.to_ne_bytes());
    buf[12..16].copy_from_slice(&selection.to_ne_bytes());
    buf[16..20].copy_from_slice(&target.to_ne_bytes());
    buf[20..24].copy_from_slice(&property.to_ne_bytes());
    buf
}

/// Encodes an X11 wire-format format-32 `ClientMessage` event (32 bytes, native endian) for `xcb_send_event_checked`.
pub(super) fn encode_xcb_client_message_32(
    window: u32,
    message_type: u32,
    data: [u32; 5],
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = 33; // ClientMessage
    buf[1] = 32; // format = 32
    buf[4..8].copy_from_slice(&window.to_ne_bytes());
    buf[8..12].copy_from_slice(&message_type.to_ne_bytes());
    for (i, word) in data.into_iter().enumerate() {
        let off = 12 + i * 4;
        buf[off..off + 4].copy_from_slice(&word.to_ne_bytes());
    }
    buf
}

/// Encodes an X11 wire-format `KeyPress` (2) / `KeyRelease` (3) event (32 bytes, native endian) for `xcb_send_event_checked`.
#[expect(
    clippy::too_many_arguments,
    reason = "matches X11 core KeyPress/KeyRelease wire event fields 1:1"
)]
pub(super) fn encode_xcb_key_event(
    pressed: bool,
    keycode: u8,
    time: u32,
    root: u32,
    event_win: u32,
    child: u32,
    root_x: i16,
    root_y: i16,
    event_x: i16,
    event_y: i16,
    state: u16,
    same_screen: bool,
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = if pressed { 2 } else { 3 };
    buf[1] = keycode;
    buf[4..8].copy_from_slice(&time.to_ne_bytes());
    buf[8..12].copy_from_slice(&root.to_ne_bytes());
    buf[12..16].copy_from_slice(&event_win.to_ne_bytes());
    buf[16..20].copy_from_slice(&child.to_ne_bytes());
    buf[20..22].copy_from_slice(&root_x.to_ne_bytes());
    buf[22..24].copy_from_slice(&root_y.to_ne_bytes());
    buf[24..26].copy_from_slice(&event_x.to_ne_bytes());
    buf[26..28].copy_from_slice(&event_y.to_ne_bytes());
    buf[28..30].copy_from_slice(&state.to_ne_bytes());
    buf[30] = u8::from(same_screen);
    buf
}

linux_symbols! {
    struct XShmFns {
        required query: unsafe extern "C" fn(Ptr) -> c_int = "XShmQueryExtension";
        optional get_event_base: unsafe extern "C" fn(Ptr) -> c_int = "XShmGetEventBase";
        required create_image: unsafe extern "C" fn(
            Ptr,
            Ptr,
            c_uint,
            c_int,
            *mut c_char,
            *mut XShmSegmentInfo,
            c_uint,
            c_uint,
        ) -> *mut XImage = "XShmCreateImage";
        required put_image: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            Ptr,
            *mut XImage,
            c_int,
            c_int,
            c_int,
            c_int,
            c_uint,
            c_uint,
            c_int,
        ) -> c_int = "XShmPutImage";
    }
}

impl XShmFns {
    fn open(dpy: Ptr) -> Option<Self> {
        // Never dlclose libXext after registering extension hooks on `dpy`.
        let lib = unsafe { dlopen(c"libXext.so.6".as_ptr(), 1) };
        if lib.is_null() {
            return None;
        }
        let fns = unsafe { Self::load(lib) }.ok()?;
        (unsafe { (fns.query)(dpy) } != 0).then_some(fns)
    }
}

struct XShmBuffer {
    image: *mut XImage,
    info: Box<XShmSegmentInfo>,
    width: u32,
    height: u32,
    size: usize,
    attached: bool,
    /// Exact X11 request serial of the in-flight completion-bearing `XShmPutImage` on this slot,
    /// or `None` when the slot is idle and safe for CPU writes.
    pending_serial: Option<c_ulong>,
}

/// Returns `true` iff an `XShmCompletionEvent` with request `ev_serial` matches or supersedes
/// `pending_serial` in X11 modular sequence-number arithmetic, rejecting stale older completion
/// events so they can never prematurely release a newer submission on the same SHM segment.
#[inline]
fn x11_shm_completion_releases_slot(pending_serial: Option<c_ulong>, ev_serial: c_ulong) -> bool {
    let Some(expected) = pending_serial else {
        return false;
    };
    (ev_serial.wrapping_sub(expected) as c_long) >= 0
}

impl XShmBuffer {
    fn destroy(
        mut self,
        dpy: Ptr,
        flush: unsafe extern "C" fn(Ptr) -> c_int,
        xcb: Option<&XcbChecked>,
    ) {
        unsafe {
            if self.attached {
                flush(dpy);
                if let Some(xcb) = xcb {
                    let _ = xcb.shm_detach_checked(self.info.shmseg as u32);
                }
                self.attached = false;
            }
            if !self.image.is_null() {
                (*self.image).data = null_mut();
                if let Some(d) = (*self.image).f.destroy_image {
                    d(self.image);
                }
                self.image = null_mut();
            }
            if !self.info.shmaddr.is_null() && self.info.shmaddr != (-1isize) as *mut c_char {
                shmdt(self.info.shmaddr.cast());
                self.info.shmaddr = null_mut();
            }
        }
    }
}

/// Heap-owned XIM preedit callback state so C callbacks never alias `&mut X11Window`.
struct X11ImeState {
    preedit: String,
    events: Vec<NativeImeEvent>,
}

impl X11ImeState {
    fn new() -> Self {
        Self {
            preedit: String::new(),
            events: Vec::new(),
        }
    }
    fn apply_draw(&mut self, chg_first: i32, chg_length: i32, insert: Option<&str>) {
        let chars: Vec<char> = self.preedit.chars().collect();
        let start = (chg_first.max(0) as usize).min(chars.len());
        let end = start
            .saturating_add(chg_length.max(0) as usize)
            .min(chars.len());
        let mut next = String::new();
        for &c in &chars[..start] {
            next.push(c);
        }
        if let Some(s) = insert {
            next.push_str(s);
        }
        for &c in &chars[end..] {
            next.push(c);
        }
        self.preedit = next;
        if self.preedit.is_empty() {
            self.events.push(NativeImeEvent::Clear);
        } else {
            self.events
                .push(NativeImeEvent::Preedit(self.preedit.clone()));
        }
    }
    fn clear(&mut self) {
        if !self.preedit.is_empty() {
            self.preedit.clear();
            self.events.push(NativeImeEvent::Clear);
        }
    }
}

unsafe fn decode_xim_text(t: &XimText) -> Option<String> {
    if t.string.is_null() {
        return None;
    }
    if t.encoding_is_wchar == 0 {
        // Per Xlib `XIMText`, `length` is a character count while `string.multi_byte` is
        // NUL-terminated. Never truncate the byte slice to `length` bytes (corrupts multibyte UTF-8).
        let bytes = unsafe { CStr::from_ptr(t.string) }.to_bytes();
        Some(decode_x11_key_bytes(bytes))
    } else {
        // On Linux LP64, `wchar_t` is 32-bit Unicode scalar value (`u32`).
        let count = usize::from(t.length);
        let base = t.string.cast::<u32>();
        let mut out = String::with_capacity(count);
        for i in 0..count {
            let wc = unsafe { std::ptr::read_unaligned(base.add(i)) };
            let ch = char::from_u32(wc).unwrap_or(char::REPLACEMENT_CHARACTER);
            if !ch.is_control() {
                out.push(ch);
            }
        }
        Some(out)
    }
}

/// Xlib `XShmPutImage` returns `Status` (`True` = non-zero on success, `False` = `0` on failure).
#[inline]
pub(super) const fn shm_put_image_succeeded(status: c_int) -> bool {
    status != 0
}

/// Only depth-32 ARGB X11 visuals composite per-pixel alpha; depth-24 visuals ignore the alpha byte
/// and must receive straight RGB without black-matting.
#[inline]
pub(super) const fn x11_cpu_surface_alpha(depth: c_uint) -> CpuSurfaceAlpha {
    if depth == 32 {
        CpuSurfaceAlpha::AlphaAware
    } else {
        CpuSurfaceAlpha::Opaque
    }
}

fn shm_image_matches_packed_rgba32(
    bits_per_pixel: c_int,
    bytes_per_line: c_int,
    img_height: c_int,
    w: u32,
    h: u32,
) -> Option<usize> {
    let expected_stride = (w as usize)
        .checked_mul(4)
        .and_then(|n| c_int::try_from(n).ok())?;
    let expected_height = c_int::try_from(h).ok()?;
    if bits_per_pixel != 32 || bytes_per_line != expected_stride || img_height != expected_height {
        return None;
    }
    let size = (bytes_per_line as usize).checked_mul(img_height as usize)?;
    (size > 0).then_some(size)
}

unsafe extern "C" fn xim_preedit_start(_ic: Ptr, _client: Ptr, _call: Ptr) -> c_int {
    -1
}
unsafe extern "C" fn xim_preedit_done(_ic: Ptr, client: Ptr, _call: Ptr) {
    if !client.is_null() {
        unsafe { &mut *client.cast::<X11ImeState>() }.clear();
    }
}
unsafe extern "C" fn xim_preedit_caret(_ic: Ptr, _client: Ptr, _call: Ptr) {}
unsafe extern "C" fn xim_preedit_draw(_ic: Ptr, client: Ptr, call: Ptr) {
    if client.is_null() || call.is_null() {
        return;
    }
    let st = unsafe { &mut *client.cast::<X11ImeState>() };
    let draw = unsafe { &*call.cast::<XimPreeditDrawCallbackStruct>() };
    let insert = if !draw.text.is_null() {
        let t = unsafe { &*draw.text };
        unsafe { decode_xim_text(t) }
    } else {
        None
    };
    st.apply_draw(draw.chg_first, draw.chg_length, insert.as_deref());
}

type XGetWindowPropertyFn = unsafe extern "C" fn(
    Ptr,
    c_ulong,
    c_ulong,
    c_long,
    c_long,
    c_int,
    c_ulong,
    *mut c_ulong,
    *mut c_int,
    *mut c_ulong,
    *mut c_ulong,
    *mut *mut u8,
) -> c_int;
type Xutf8LookupStringFn =
    unsafe extern "C" fn(Ptr, Ptr, *mut c_char, c_int, *mut c_ulong, *mut c_int) -> c_int;
type XCreateIcFn = unsafe extern "C" fn(Ptr, ...) -> Ptr;
type XSetIcValuesFn = unsafe extern "C" fn(Ptr, ...) -> *mut c_char;
type XVaCreateNestedListFn = unsafe extern "C" fn(c_int, ...) -> Ptr;

/// Tracks held left/right X11 modifier keysyms so `XKeyEvent` (whose `state` reports the
/// pre-event modifier mask) emits post-event [`NativeMods`], keeping a modifier active while
/// either its left or right key remains held and reconciling against X11's authoritative mask.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct X11ModTracker {
    held: u8,
}

impl X11ModTracker {
    const L_SHIFT: u8 = 1 << 0;
    const R_SHIFT: u8 = 1 << 1;
    const L_CTRL: u8 = 1 << 2;
    const R_CTRL: u8 = 1 << 3;
    const L_ALT: u8 = 1 << 4;
    const R_ALT: u8 = 1 << 5;
    const L_META: u8 = 1 << 6;
    const R_META: u8 = 1 << 7;

    const SHIFT_MASK: u8 = Self::L_SHIFT | Self::R_SHIFT;
    const CTRL_MASK: u8 = Self::L_CTRL | Self::R_CTRL;
    const ALT_MASK: u8 = Self::L_ALT | Self::R_ALT;
    const META_MASK: u8 = Self::L_META | Self::R_META;

    fn clear(&mut self) {
        self.held = 0;
    }

    fn reconcile(&mut self, state_mods: NativeMods) {
        if !state_mods.shift {
            self.held &= !Self::SHIFT_MASK;
        }
        if !state_mods.ctrl {
            self.held &= !Self::CTRL_MASK;
        }
        if !state_mods.alt {
            self.held &= !Self::ALT_MASK;
        }
        if !state_mods.meta {
            self.held &= !Self::META_MASK;
        }
    }

    fn bit_for_keysym(ks: c_ulong, state_mods: NativeMods, held: u8) -> Option<u8> {
        match ks {
            0xFFE1 => Some(Self::L_SHIFT),
            0xFFE2 => Some(Self::R_SHIFT),
            0xFFE3 => Some(Self::L_CTRL),
            0xFFE4 => Some(Self::R_CTRL),
            0xFFE9 => Some(Self::L_ALT),
            0xFFEA => Some(Self::R_ALT),
            0xFFEB | 0xFFED => Some(Self::L_META),
            0xFFEC | 0xFFEE => Some(Self::R_META),
            // On standard pc105 XKB layouts, Shift+Alt looks up `XK_Meta_L`/`XK_Meta_R`
            // (`0xFFE7`/`0xFFE8`) on the physical Alt key (`Mod1Mask`).
            0xFFE7 => Some(
                if (held & Self::L_ALT) != 0
                    || ((state_mods.alt || state_mods.shift) && !state_mods.meta)
                {
                    Self::L_ALT
                } else {
                    Self::L_META
                },
            ),
            0xFFE8 => Some(
                if (held & Self::R_ALT) != 0
                    || ((state_mods.alt || state_mods.shift) && !state_mods.meta)
                {
                    Self::R_ALT
                } else {
                    Self::R_META
                },
            ),
            _ => None,
        }
    }

    const fn is_modifier_keysym(ks: c_ulong) -> bool {
        // Shift/Ctrl/Caps/Meta/Alt/Super/Hyper (0xFFE1..=0xFFEE), AltGr / ISO_Level3_Shift (0xFE03),
        // and NumLock (0xFF7F).
        matches!(ks, 0xFFE1..=0xFFEE | 0xFE03 | 0xFF7F)
    }

    fn on_key(&mut self, state_mods: NativeMods, ks: c_ulong, is_press: bool) -> NativeMods {
        self.reconcile(state_mods);
        let mut out = state_mods;
        if let Some(bit) = Self::bit_for_keysym(ks, state_mods, self.held) {
            if is_press {
                self.held |= bit;
            } else {
                self.held &= !bit;
            }
            if (bit & Self::SHIFT_MASK) != 0 {
                out.shift = (self.held & Self::SHIFT_MASK) != 0;
            } else if (bit & Self::CTRL_MASK) != 0 {
                out.ctrl = (self.held & Self::CTRL_MASK) != 0;
            } else if (bit & Self::ALT_MASK) != 0 {
                out.alt = (self.held & Self::ALT_MASK) != 0;
            } else if (bit & Self::META_MASK) != 0 {
                out.meta = (self.held & Self::META_MASK) != 0;
            }
        }
        out
    }
}

#[repr(C)]
struct XGenericEventCookie {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    extension: c_int,
    evtype: c_int,
    cookie: c_uint,
    data: Ptr,
}

#[repr(C)]
struct XiEventMask {
    deviceid: c_int,
    mask_len: c_int,
    mask: *mut u8,
}

#[repr(C)]
struct XiAnyClassInfo {
    ty: c_int,
    sourceid: c_int,
}

#[repr(C)]
struct XiValuatorClassInfo {
    ty: c_int,
    sourceid: c_int,
    number: c_int,
    label: c_ulong,
    min: f64,
    max: f64,
    value: f64,
    resolution: c_int,
    mode: c_int,
}

#[repr(C)]
struct XiScrollClassInfo {
    ty: c_int,
    sourceid: c_int,
    number: c_int,
    scroll_type: c_int,
    increment: f64,
    flags: c_int,
}

#[repr(C)]
struct XiDeviceInfo {
    deviceid: c_int,
    name: *mut c_char,
    use_kind: c_int,
    attachment: c_int,
    enabled: c_int,
    num_classes: c_int,
    classes: *mut *mut XiAnyClassInfo,
}

#[repr(C)]
struct XiButtonState {
    mask_len: c_int,
    mask: *mut u8,
}

#[repr(C)]
struct XiValuatorState {
    mask_len: c_int,
    mask: *mut u8,
    values: *mut f64,
}

#[repr(C)]
struct XiModifierState {
    base: c_int,
    latched: c_int,
    locked: c_int,
    effective: c_int,
}

#[repr(C)]
struct XiDeviceEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    extension: c_int,
    evtype: c_int,
    time: c_ulong,
    deviceid: c_int,
    sourceid: c_int,
    detail: c_int,
    root: c_ulong,
    event: c_ulong,
    child: c_ulong,
    root_x: f64,
    root_y: f64,
    event_x: f64,
    event_y: f64,
    flags: c_int,
    buttons: XiButtonState,
    valuators: XiValuatorState,
    mods: XiModifierState,
    group: XiModifierState,
}

#[repr(C)]
struct XiDeviceChangedEvent {
    ev_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: Ptr,
    extension: c_int,
    evtype: c_int,
    time: c_ulong,
    deviceid: c_int,
    sourceid: c_int,
    reason: c_int,
    num_classes: c_int,
    classes: *mut *mut XiAnyClassInfo,
}

const XI_ALL_DEVICES: c_int = 0;
const XI_ALL_MASTER_DEVICES: c_int = 1;
const XI_DEVICE_CHANGED: c_int = 1;
const XI_BUTTON_PRESS: c_int = 4;
const XI_BUTTON_RELEASE: c_int = 5;
const XI_MOTION: c_int = 6;
const XI_VALUATOR_CLASS: c_int = 2;
const XI_SCROLL_CLASS: c_int = 3;
const XI_SCROLL_TYPE_VERTICAL: c_int = 1;
const XI_SCROLL_TYPE_HORIZONTAL: c_int = 2;
const XI_POINTER_EMULATED: c_int = 1 << 16;

linux_symbols! {
    /// Process-lifetime `libXi.so.6` function table for optional XInput2 2.2 smooth scroll.
    struct Xi2Fns {
        required query_version:
            unsafe extern "C" fn(Ptr, *mut c_int, *mut c_int) -> c_int = "XIQueryVersion";
        required select_events:
            unsafe extern "C" fn(Ptr, c_ulong, *mut XiEventMask, c_int) -> c_int = "XISelectEvents";
        required query_device:
            unsafe extern "C" fn(Ptr, c_int, *mut c_int) -> *mut XiDeviceInfo = "XIQueryDevice";
        required free_device_info:
            unsafe extern "C" fn(*mut XiDeviceInfo) = "XIFreeDeviceInfo";
    }
}

static XI2_FNS: std::sync::OnceLock<Option<Xi2Fns>> = std::sync::OnceLock::new();

fn xi2_fns() -> Option<&'static Xi2Fns> {
    XI2_FNS
        .get_or_init(|| {
            // Never `dlclose` `libXi.so.6`: XInput2 registers Xlib extension close hooks on `Display`.
            let lib = unsafe { dlopen(c"libXi.so.6".as_ptr(), 1) };
            if lib.is_null() {
                return None;
            }
            unsafe { Xi2Fns::load(lib) }.ok()
        })
        .as_ref()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Xi2ScrollValuator {
    pub(super) deviceid: i32,
    pub(super) number: i32,
    pub(super) vertical: bool,
    pub(super) increment: f64,
    pub(super) last_value: Option<f64>,
}

/// Tracks per-device XInput2 smooth-scroll valuators and deduplicates emulated `Button4..7` clicks.
#[derive(Debug, Default, Clone)]
pub(super) struct Xi2ScrollState {
    valuators: Vec<Xi2ScrollValuator>,
}

impl Xi2ScrollState {
    pub(super) fn clear(&mut self) {
        self.valuators.clear();
    }

    pub(super) fn upsert_scroll(
        &mut self,
        deviceid: i32,
        number: i32,
        vertical: bool,
        increment: f64,
    ) {
        if !increment.is_finite() || increment.abs() < 1e-9 {
            return;
        }
        if let Some(v) = self
            .valuators
            .iter_mut()
            .find(|v| v.deviceid == deviceid && v.number == number)
        {
            v.vertical = vertical;
            v.increment = increment;
        } else {
            self.valuators.push(Xi2ScrollValuator {
                deviceid,
                number,
                vertical,
                increment,
                last_value: None,
            });
        }
    }

    pub(super) fn sync_valuator_baseline(&mut self, deviceid: i32, number: i32, value: f64) {
        if !value.is_finite() {
            return;
        }
        if let Some(v) = self
            .valuators
            .iter_mut()
            .find(|v| v.deviceid == deviceid && v.number == number)
        {
            v.last_value = Some(value);
        }
    }

    /// Clears cached valuator baselines without dropping registered scroll axes.
    ///
    /// Called on pointer leave/enter (and as the failure fallback if `XIQueryDevice` fails) so
    /// scroll accumulated while the pointer was over other windows can never dump as one huge
    /// delta jump on the first wheel tick after re-entering.
    pub(super) fn reset_baselines(&mut self) {
        for v in &mut self.valuators {
            v.last_value = None;
        }
    }

    pub(super) fn has_scroll_valuators_for(&self, deviceid: i32) -> bool {
        self.valuators.iter().any(|v| v.deviceid == deviceid)
    }

    pub(super) fn has_any_scroll_valuators(&self) -> bool {
        !self.valuators.is_empty()
    }

    /// Processes a valuator update from `XI_Motion`, returning `(dx, dy)` scroll detents when
    /// `number` is a registered scroll valuator for `sourceid` (or `deviceid`).
    pub(super) fn on_motion_valuator(
        &mut self,
        sourceid: i32,
        deviceid: i32,
        number: i32,
        value: f64,
    ) -> Option<(f32, f32)> {
        if !value.is_finite() {
            return None;
        }
        let idx = self
            .valuators
            .iter()
            .position(|v| v.deviceid == sourceid && v.number == number)
            .or_else(|| {
                self.valuators
                    .iter()
                    .position(|v| v.deviceid == deviceid && v.number == number)
            })?;
        let slot = &mut self.valuators[idx];
        let prev = slot.last_value.replace(value)?;
        let delta = value - prev;
        if !delta.is_finite() || delta.abs() < 1e-9 {
            return None;
        }
        let detents = delta / slot.increment;
        if !detents.is_finite() || detents.abs() < 1e-6 {
            return None;
        }
        if slot.vertical {
            // XI2 spec: positive delta/increment = Button5 (down -> negative dy).
            Some((0.0, (-detents) as f32))
        } else {
            // XI2 spec: positive delta/increment = Button7 (right -> positive dx).
            Some((detents as f32, 0.0))
        }
    }

    /// Returns `true` when an emulated legacy `Button4..7` event should be suppressed because
    /// XI2 smooth-scroll valuators already deliver high-resolution scroll deltas.
    pub(super) fn should_suppress_legacy_scroll_button(
        &self,
        sourceid: i32,
        deviceid: i32,
        button: u32,
        is_emulated: bool,
        is_send_event: bool,
    ) -> bool {
        if is_send_event || !(4..=7).contains(&button) || !is_emulated {
            return false;
        }
        self.has_scroll_valuators_for(sourceid)
            || self.has_scroll_valuators_for(deviceid)
            || self.has_any_scroll_valuators()
    }
}

unsafe fn xi2_load_classes(
    state: &mut Xi2ScrollState,
    deviceid: i32,
    classes: *mut *mut XiAnyClassInfo,
    num_classes: c_int,
) {
    if classes.is_null() || num_classes <= 0 {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(classes, num_classes as usize) };
    // First pass: register scroll classes (so second pass can seed baselines for them).
    for &cls in slice {
        if cls.is_null() {
            continue;
        }
        let ty = unsafe { (*cls).ty };
        if ty == XI_SCROLL_CLASS {
            let sc = unsafe { &*cls.cast::<XiScrollClassInfo>() };
            let vertical = match sc.scroll_type {
                XI_SCROLL_TYPE_VERTICAL => true,
                XI_SCROLL_TYPE_HORIZONTAL => false,
                _ => continue,
            };
            let target_dev = if sc.sourceid > 0 {
                sc.sourceid
            } else {
                deviceid
            };
            state.upsert_scroll(target_dev, sc.number, vertical, sc.increment);
            if target_dev != deviceid {
                state.upsert_scroll(deviceid, sc.number, vertical, sc.increment);
            }
        }
    }
    // Second pass: sync initial/current valuator baselines so the first scroll never jumps.
    for &cls in slice {
        if cls.is_null() {
            continue;
        }
        let ty = unsafe { (*cls).ty };
        if ty == XI_VALUATOR_CLASS {
            let vc = unsafe { &*cls.cast::<XiValuatorClassInfo>() };
            let target_dev = if vc.sourceid > 0 {
                vc.sourceid
            } else {
                deviceid
            };
            state.sync_valuator_baseline(target_dev, vc.number, vc.value);
            if target_dev != deviceid {
                state.sync_valuator_baseline(deviceid, vc.number, vc.value);
            }
        }
    }
}

fn xi2_query_all_scroll_devices(dpy: Ptr, xi2: &Xi2Fns, state: &mut Xi2ScrollState) {
    state.clear();
    let mut ndevices: c_int = 0;
    let infos = unsafe { (xi2.query_device)(dpy, XI_ALL_DEVICES, &mut ndevices) };
    if infos.is_null() {
        return;
    }
    if ndevices > 0 {
        let slice = unsafe { std::slice::from_raw_parts(infos, ndevices as usize) };
        for dev in slice {
            if dev.enabled != 0 {
                unsafe {
                    xi2_load_classes(state, dev.deviceid, dev.classes, dev.num_classes);
                }
            }
        }
    }
    unsafe { (xi2.free_device_info)(infos) };
}

/// Refreshes XI2 scroll valuator baselines from the X server on pointer entry so scroll
/// accumulated outside our window is discarded cleanly.
///
/// Clears all cached baselines first (`last_value = None`) so even if `XIQueryDevice` fails,
/// the first `XI_Motion` after re-entry seeds the baseline instead of emitting a giant jump.
fn xi2_refresh_scroll_baselines(dpy: Ptr, xi2: &Xi2Fns, state: &mut Xi2ScrollState) {
    state.reset_baselines();
    let mut ndevices: c_int = 0;
    let infos = unsafe { (xi2.query_device)(dpy, XI_ALL_DEVICES, &mut ndevices) };
    if infos.is_null() {
        return;
    }
    if ndevices > 0 {
        let slice = unsafe { std::slice::from_raw_parts(infos, ndevices as usize) };
        for dev in slice {
            if dev.enabled != 0 {
                unsafe {
                    xi2_load_classes(state, dev.deviceid, dev.classes, dev.num_classes);
                }
            }
        }
    }
    unsafe { (xi2.free_device_info)(infos) };
}

fn init_xi2_for_window(
    fns: &XlibFns,
    dpy: Ptr,
    win: c_ulong,
    xcb: Option<&XcbChecked>,
    parent: c_ulong,
) -> Option<(c_int, Xi2ScrollState)> {
    let xi2 = xi2_fns()?;
    let qe = fns.query_extension?;
    let _ = (fns.get_event_data?, fns.free_event_data?);
    let (mut opcode, mut first_ev, mut first_err) = (0, 0, 0);
    if unsafe {
        qe(
            dpy,
            c"XInputExtension".as_ptr(),
            &mut opcode,
            &mut first_ev,
            &mut first_err,
        )
    } == 0
    {
        return None;
    }
    let (mut major, mut minor) = (2, 2);
    if unsafe { (xi2.query_version)(dpy, &mut major, &mut minor) } != 0 {
        return None;
    }
    if major < 2 || (major == 2 && minor < 2) {
        return None;
    }
    let mut state = Xi2ScrollState::default();
    xi2_query_all_scroll_devices(dpy, xi2, &mut state);
    if parent != 0 && xcb.is_some_and(|x| x.get_geometry(win as u32).is_none()) {
        return None;
    }
    let mut mask_bytes = [0u8; 4];
    // Note: `XI_HierarchyChanged` is only legal on `root_win` with `XIAllDevices`; selecting it
    // on `win` with `XIAllMasterDevices` causes `BadValue (0xb)`. `XI_DeviceChanged` already
    // delivers updated scroll classes and valuator baselines whenever the active slave changes.
    for ev in [
        XI_DEVICE_CHANGED,
        XI_BUTTON_PRESS,
        XI_BUTTON_RELEASE,
        XI_MOTION,
    ] {
        let byte_idx = (ev as usize) >> 3;
        let bit = 1u8 << ((ev as usize) & 7);
        mask_bytes[byte_idx] |= bit;
    }
    let mut ev_mask = XiEventMask {
        deviceid: XI_ALL_MASTER_DEVICES,
        mask_len: mask_bytes.len() as c_int,
        mask: mask_bytes.as_mut_ptr(),
    };
    if unsafe { (xi2.select_events)(dpy, win, &mut ev_mask, 1) } != 0 {
        return None;
    }
    Some((opcode, state))
}

linux_symbols! {
    #[derive(Copy, Clone)]
    struct XlibFns {
        required open_dpy: unsafe extern "C" fn(*const c_char) -> Ptr = "XOpenDisplay";
        required default_root: unsafe extern "C" fn(Ptr) -> c_ulong = "XDefaultRootWindow";
        required default_screen: unsafe extern "C" fn(Ptr) -> c_int = "XDefaultScreen";
        required default_depth: unsafe extern "C" fn(Ptr, c_int) -> c_int = "XDefaultDepth";
        required default_visual: unsafe extern "C" fn(Ptr, c_int) -> Ptr = "XDefaultVisual";
        required create_win: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_int,
            c_int,
            c_uint,
            c_uint,
            c_uint,
            c_ulong,
            c_ulong,
        ) -> c_ulong = "XCreateSimpleWindow";
        optional create_window: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_int,
            c_int,
            c_uint,
            c_uint,
            c_uint,
            c_int,
            c_uint,
            Ptr,
            c_ulong,
            *mut XSetWindowAttributes,
        ) -> c_ulong = "XCreateWindow";
        optional match_visual:
            unsafe extern "C" fn(Ptr, c_int, c_int, c_int, *mut XVisualInfo) -> c_int =
            "XMatchVisualInfo";
        optional get_visual_info:
            unsafe extern "C" fn(Ptr, c_long, *mut XVisualInfo, *mut c_int) -> *mut XVisualInfo =
            "XGetVisualInfo";
        optional query_extension: unsafe extern "C" fn(
            Ptr,
            *const c_char,
            *mut c_int,
            *mut c_int,
            *mut c_int,
        ) -> c_int = "XQueryExtension";
        optional get_event_data:
            unsafe extern "C" fn(Ptr, *mut XGenericEventCookie) -> c_int = "XGetEventData";
        optional free_event_data:
            unsafe extern "C" fn(Ptr, *mut XGenericEventCookie) = "XFreeEventData";
        optional create_cmap:
            unsafe extern "C" fn(Ptr, c_ulong, Ptr, c_int) -> c_ulong = "XCreateColormap";
        optional free_cmap: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XFreeColormap";
        required select_input: unsafe extern "C" fn(Ptr, c_ulong, c_long) -> c_int = "XSelectInput";
        required map_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XMapWindow";
        optional unmap_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XUnmapWindow";
        required create_gc: unsafe extern "C" fn(Ptr, c_ulong, c_ulong, Ptr) -> Ptr = "XCreateGC";
        required free_gc: unsafe extern "C" fn(Ptr, Ptr) -> c_int = "XFreeGC";
        required pending: unsafe extern "C" fn(Ptr) -> c_int = "XPending";
        required next_event: unsafe extern "C" fn(Ptr, Ptr) -> c_int = "XNextEvent";
        optional peek_event: unsafe extern "C" fn(Ptr, Ptr) -> c_int = "XPeekEvent";
        required create_image: unsafe extern "C" fn(
            Ptr,
            Ptr,
            c_uint,
            c_int,
            c_int,
            *mut c_char,
            c_uint,
            c_uint,
            c_int,
            c_int,
        ) -> *mut XImage = "XCreateImage";
        required put_image: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            Ptr,
            *mut XImage,
            c_int,
            c_int,
            c_int,
            c_int,
            c_uint,
            c_uint,
        ) -> c_int = "XPutImage";
        required flush: unsafe extern "C" fn(Ptr) -> c_int = "XFlush";
        required resize_win:
            unsafe extern "C" fn(Ptr, c_ulong, c_uint, c_uint) -> c_int = "XResizeWindow";
        optional move_resize_win:
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int =
            "XMoveResizeWindow";
        optional move_win: unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int) -> c_int = "XMoveWindow";
        required destroy_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XDestroyWindow";
        required close_dpy: unsafe extern "C" fn(Ptr) -> c_int = "XCloseDisplay";
        required connection_number: unsafe extern "C" fn(Ptr) -> c_int = "XConnectionNumber";
        optional get_attrs:
            unsafe extern "C" fn(Ptr, c_ulong, *mut XWindowAttributes) -> c_int =
            "XGetWindowAttributes";
        optional get_geometry: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            *mut c_ulong,
            *mut c_int,
            *mut c_int,
            *mut c_uint,
            *mut c_uint,
            *mut c_uint,
            *mut c_uint,
        ) -> c_int = "XGetGeometry";
        optional change_attrs:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, *mut XSetWindowAttributes) -> c_int =
            "XChangeWindowAttributes";
        optional rm_string: unsafe extern "C" fn(Ptr) -> *const c_char = "XResourceManagerString";
        optional lookup_string:
            unsafe extern "C" fn(Ptr, *mut c_char, c_int, *mut c_ulong, Ptr) -> c_int =
            "XLookupString";
        optional utf8_lookup_string: Xutf8LookupStringFn = "Xutf8LookupString";
        optional filter_event: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XFilterEvent";
        optional open_im:
            unsafe extern "C" fn(Ptr, Ptr, *mut c_char, *mut c_char) -> Ptr = "XOpenIM";
        optional create_ic: XCreateIcFn = "XCreateIC";
        optional get_im_values:
            unsafe extern "C" fn(Ptr, ...) -> *mut c_char = "XGetIMValues";
        optional set_ic_focus: unsafe extern "C" fn(Ptr) = "XSetICFocus";
        optional unset_ic_focus: unsafe extern "C" fn(Ptr) = "XUnsetICFocus";
        optional reset_ic: unsafe extern "C" fn(Ptr) -> *mut c_char = "Xutf8ResetIC" | "XmbResetIC";
        optional destroy_ic: unsafe extern "C" fn(Ptr) = "XDestroyIC";
        optional close_im: unsafe extern "C" fn(Ptr) -> c_int = "XCloseIM";
        optional set_ic_values: XSetIcValuesFn = "XSetICValues";
        optional va_create_nested_list: XVaCreateNestedListFn = "XVaCreateNestedList";
        optional set_wm_normal_hints:
            unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints) = "XSetWMNormalHints";
        optional get_wm_normal_hints:
            unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints, *mut c_long) -> c_int =
            "XGetWMNormalHints";
        optional get_input_focus:
            unsafe extern "C" fn(Ptr, *mut c_ulong, *mut c_int) -> c_int = "XGetInputFocus";
        optional set_input_focus:
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_ulong) -> c_int = "XSetInputFocus";
        optional set_error_handler:
            unsafe extern "C" fn(XErrorHandler) -> XErrorHandler = "XSetErrorHandler";
        optional sync: unsafe extern "C" fn(Ptr, c_int) -> c_int = "XSync";
        optional next_request: unsafe extern "C" fn(Ptr) -> c_ulong = "XNextRequest";
        optional intern_atom:
            unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_ulong = "XInternAtom";
        optional set_sel_owner:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong) -> c_int = "XSetSelectionOwner";
        optional get_sel_owner: unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong = "XGetSelectionOwner";
        optional convert_sel:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int =
            "XConvertSelection";
        optional change_prop: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *const u8,
            c_int,
        ) -> c_int = "XChangeProperty";
        optional delete_prop:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int = "XDeleteProperty";
        optional get_win_prop: XGetWindowPropertyFn = "XGetWindowProperty";
        optional xfree: unsafe extern "C" fn(Ptr) -> c_int = "XFree";
        optional send_event:
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_long, Ptr) -> c_int = "XSendEvent";
        optional keysym_to_keycode:
            unsafe extern "C" fn(Ptr, c_ulong) -> u8 = "XKeysymToKeycode";
        optional translate_coords: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *mut c_int,
            *mut c_int,
            *mut c_ulong,
        ) -> c_int = "XTranslateCoordinates";
        optional query_tree: unsafe extern "C" fn(
            Ptr,
            c_ulong,
            *mut c_ulong,
            *mut c_ulong,
            *mut *mut c_ulong,
            *mut c_uint,
        ) -> c_int = "XQueryTree";
        optional set_transient_for:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int = "XSetTransientForHint";
        optional set_background:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int = "XSetWindowBackground";
        optional create_font_cursor:
            unsafe extern "C" fn(Ptr, c_uint) -> c_ulong = "XCreateFontCursor";
        optional define_cursor:
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int = "XDefineCursor";
        optional undefine_cursor:
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XUndefineCursor";
        optional free_cursor: unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XFreeCursor";
        optional ungrab_pointer:
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int = "XUngrabPointer";
    }
}

struct XDisplay {
    lib: Ptr,
    dpy: Ptr,
    close: unsafe extern "C" fn(Ptr) -> c_int,
}
impl Drop for XDisplay {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.dpy);
            dlclose(self.lib);
        }
    }
}

#[derive(Clone, Copy)]
struct XdndAtoms {
    aware: c_ulong,
    enter: c_ulong,
    pos: c_ulong,
    leave: c_ulong,
    drop_ev: c_ulong,
    status: c_ulong,
    finished: c_ulong,
    selection: c_ulong,
    copy: c_ulong,
    uri_list: c_ulong,
}

// The worker owns a separate connection and requestor. It cannot consume UI events,
// stale replies, or the property of a concurrent drag.
// Preserves connection/protocol/timeout errors as `ClipboardReadResult::Failed` while
// returning `ClipboardReadResult::Ready(None)` when the selection owner has no text targets.
fn read_selection(
    selection: u32,
    prop: u32,
    atoms: X11ClipboardAtoms,
) -> super::ClipboardReadResult {
    use super::ClipboardReadResult;
    use std::time::{Duration, Instant};
    use x11rb::{
        connection::Connection,
        protocol::{Event, xproto::*},
    };
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return ClipboardReadResult::Failed;
    };
    let Ok(win) = conn.generate_id() else {
        return ClipboardReadResult::Failed;
    };
    if conn
        .create_window(
            0,
            win,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .is_err()
    {
        return ClipboardReadResult::Failed;
    }
    let mut fd = PollFd {
        fd: conn.stream().as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };
    for target in [atoms.utf8_string, XA_STRING]
        .into_iter()
        .filter(|t| *t != 0)
    {
        if conn
            .convert_selection(win, selection, target as u32, prop, 0u32)
            .is_err()
            || conn.flush().is_err()
        {
            return ClipboardReadResult::Failed;
        }
        let mut deadline = Instant::now() + Duration::from_millis(100);
        let mut incr: Option<IncrAssembler> = None;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return ClipboardReadResult::Failed;
            };
            let Ok(ev) = conn.poll_for_event() else {
                return ClipboardReadResult::Failed;
            };
            match ev {
                Some(Event::SelectionNotify(e))
                    if incr.is_none()
                        && e.requestor == win
                        && e.selection == selection
                        && e.target == target as u32 =>
                {
                    if e.property == 0 {
                        break;
                    }
                    if e.property != prop {
                        return ClipboardReadResult::Failed;
                    }
                }
                Some(Event::PropertyNotify(e))
                    if incr.is_some()
                        && e.window == win
                        && e.atom == prop
                        && e.state == Property::NEW_VALUE => {}
                Some(_) => continue,
                None => {
                    // SAFETY: one poll descriptor borrows the worker connection.
                    let rc = unsafe { poll(&mut fd, 1, remaining.as_millis().max(1) as c_int) };
                    if rc < 0
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {
                        continue;
                    }
                    if rc <= 0 {
                        return ClipboardReadResult::Failed;
                    }
                    continue;
                }
            }
            let Ok(cookie) = conn.get_property(true, win, prop, AtomEnum::ANY, 0, 262144) else {
                return ClipboardReadResult::Failed;
            };
            let Ok(reply) = cookie.reply() else {
                return ClipboardReadResult::Failed;
            };
            if reply.bytes_after != 0 {
                return ClipboardReadResult::Failed;
            }
            let (ty, fmt) = (u64::from(reply.type_), i32::from(reply.format));
            if let Some(mut chunks) = incr.take() {
                match chunks.push_chunk(ty, fmt, &reply.value) {
                    Ok(false) => return chunks.finish(),
                    Ok(true) => incr = Some(chunks),
                    Err(_) => return ClipboardReadResult::Failed,
                }
            } else if ty != 0 && ty == atoms.incr {
                deadline = Instant::now() + Duration::from_millis(500);
                incr = Some(IncrAssembler::new(atoms));
            } else {
                return decode_x11_clipboard_bytes(ty, fmt, &reply.value, atoms);
            }
        }
    }
    ClipboardReadResult::Ready(None)
}

fn read_x11_property_bounded(
    conn: &impl x11rb::connection::Connection,
    win: u32,
    prop: u32,
    max_bytes: usize,
    delete_after: bool,
) -> Result<(u32, u8, Vec<u8>), morf_core::ClipboardImageOutcome> {
    use morf_core::ClipboardImageOutcome;
    use x11rb::errors::ReplyError;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    // Peek type, format, and exact byte length BEFORE transferring or allocating property data.
    let peek = conn
        .get_property(false, win, prop, AtomEnum::ANY, 0, 0)
        .map_err(ReplyError::from)
        .and_then(|c| c.reply())
        .map_err(|e| ClipboardImageOutcome::Failed(format!("X11 GetProperty peek failed: {e}")))?;
    let total_bytes = peek.bytes_after as usize;
    if total_bytes > max_bytes {
        if delete_after {
            let _ = conn.delete_property(win, prop);
            let _ = conn.flush();
        }
        return Err(ClipboardImageOutcome::Oversized {
            limit_bytes: max_bytes,
        });
    }
    if total_bytes == 0 {
        if delete_after && peek.type_ != 0 {
            let _ = conn.delete_property(win, prop);
            let _ = conn.flush();
        }
        return Ok((peek.type_, peek.format, Vec::new()));
    }

    let mut out = Vec::with_capacity(total_bytes);
    let mut long_offset = 0u32;
    const WINDOW_WORDS: u32 = 262_144; // 1 MiB per GetProperty round-trip
    loop {
        let reply = conn
            .get_property(false, win, prop, AtomEnum::ANY, long_offset, WINDOW_WORDS)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .map_err(|e| ClipboardImageOutcome::Failed(format!("X11 GetProperty failed: {e}")))?;
        if reply.type_ != peek.type_ || reply.format != peek.format {
            if delete_after {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
            }
            return Err(ClipboardImageOutcome::Failed(
                "X11 property mutated during transfer".into(),
            ));
        }
        if out.len().saturating_add(reply.value.len()) > max_bytes {
            if delete_after {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
            }
            return Err(ClipboardImageOutcome::Oversized {
                limit_bytes: max_bytes,
            });
        }
        out.extend_from_slice(&reply.value);
        if reply.bytes_after == 0 {
            break;
        }
        if reply.value.is_empty() || !reply.value.len().is_multiple_of(4) {
            if delete_after {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
            }
            return Err(ClipboardImageOutcome::Failed(
                "X11 property chunk misaligned".into(),
            ));
        }
        let Some(next_offset) = long_offset.checked_add((reply.value.len() / 4) as u32) else {
            if delete_after {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
            }
            return Err(ClipboardImageOutcome::Oversized {
                limit_bytes: max_bytes,
            });
        };
        long_offset = next_offset;
    }
    if delete_after {
        let _ = conn.delete_property(win, prop);
        let _ = conn.flush();
    }
    Ok((peek.type_, peek.format, out))
}

fn read_selection_image(
    selection: u32,
    prop: u32,
    atoms: X11ClipboardImageAtoms,
    max_bytes: usize,
    cancel: &std::sync::atomic::AtomicBool,
) -> morf_core::ClipboardImageOutcome {
    use morf_core::{ClipboardImage, ClipboardImageOutcome};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    use x11rb::{
        connection::Connection,
        errors::ReplyError,
        protocol::{Event, xproto::*},
    };

    const TARGETS_TIMEOUT: Duration = Duration::from_millis(250);
    const INITIAL_IMAGE_TIMEOUT: Duration = Duration::from_millis(1_500);
    const INCR_CHUNK_TIMEOUT: Duration = Duration::from_millis(1_500);
    const INCR_TOTAL_TIMEOUT: Duration = Duration::from_millis(5_000);
    const MAX_TARGETS_BYTES: usize = 64 * 1024;

    if cancel.load(Ordering::Acquire) {
        return ClipboardImageOutcome::Failed("clipboard image transfer cancelled".into());
    }
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return ClipboardImageOutcome::Failed("failed to connect to X11 display".into());
    };
    let Ok(win) = conn.generate_id() else {
        return ClipboardImageOutcome::Failed("failed to allocate X11 requestor window".into());
    };
    if conn
        .create_window(
            0,
            win,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .is_err()
    {
        return ClipboardImageOutcome::Failed("failed to create X11 requestor window".into());
    }

    let mut pfd = PollFd {
        fd: conn.stream().as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };

    let wait_selection_notify =
        |pfd: &mut PollFd, target: u32, timeout: Duration| -> Result<u32, ClipboardImageOutcome> {
            let deadline = Instant::now() + timeout;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(ClipboardImageOutcome::Failed(
                        "clipboard image transfer cancelled".into(),
                    ));
                }
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(ClipboardImageOutcome::Timeout);
                };
                let Ok(ev) = conn.poll_for_event() else {
                    return Err(ClipboardImageOutcome::Failed(
                        "X11 clipboard connection error".into(),
                    ));
                };
                match ev {
                    Some(Event::SelectionNotify(e))
                        if e.requestor == win && e.selection == selection && e.target == target =>
                    {
                        return Ok(e.property);
                    }
                    Some(_) => continue,
                    None => {
                        // SAFETY: `pfd` borrows the worker's live X11 socket descriptor.
                        let rc = unsafe { poll(pfd, 1, rem.as_millis().clamp(1, 20) as c_int) };
                        if rc < 0
                            && std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        if rc < 0 {
                            return Err(ClipboardImageOutcome::Failed(
                                "X11 clipboard poll error".into(),
                            ));
                        }
                    }
                }
            }
        };

    let owner_is_gone = || {
        conn.get_selection_owner(selection)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .is_ok_and(|r| r.owner == 0)
    };

    // 1. Query CLIPBOARD TARGETS first to distinguish unsupported content without forcing
    //    unnecessary conversion or confusing empty/non-image clipboards with errors.
    if conn
        .convert_selection(win, selection, atoms.targets, prop, 0u32)
        .is_err()
        || conn.flush().is_err()
    {
        return ClipboardImageOutcome::Failed("failed to query X11 clipboard TARGETS".into());
    }
    match wait_selection_notify(&mut pfd, atoms.targets, TARGETS_TIMEOUT) {
        Ok(0) => {
            return if owner_is_gone() {
                ClipboardImageOutcome::Empty
            } else {
                ClipboardImageOutcome::Unsupported
            };
        }
        Ok(ret_prop) if ret_prop == prop => {
            match read_x11_property_bounded(&conn, win, prop, MAX_TARGETS_BYTES, true) {
                Ok((ty, fmt, bytes)) => {
                    let Some(targets) = parse_x11_targets(ty, fmt, &bytes, atoms) else {
                        return ClipboardImageOutcome::Unsupported;
                    };
                    if !targets.contains(&atoms.image_png) {
                        return if targets.is_empty() && owner_is_gone() {
                            ClipboardImageOutcome::Empty
                        } else {
                            ClipboardImageOutcome::Unsupported
                        };
                    }
                }
                Err(ClipboardImageOutcome::Oversized { .. }) => {
                    return ClipboardImageOutcome::Unsupported;
                }
                Err(err) => return err,
            }
        }
        Ok(_) => {
            return ClipboardImageOutcome::Failed(
                "unexpected X11 property in TARGETS reply".into(),
            );
        }
        Err(err) => return err,
    }

    // 2. Request `image/png`.
    if conn
        .convert_selection(win, selection, atoms.image_png, prop, 0u32)
        .is_err()
        || conn.flush().is_err()
    {
        return ClipboardImageOutcome::Failed("failed to request X11 image/png selection".into());
    }
    match wait_selection_notify(&mut pfd, atoms.image_png, INITIAL_IMAGE_TIMEOUT) {
        Ok(0) => {
            return if owner_is_gone() {
                ClipboardImageOutcome::Empty
            } else {
                ClipboardImageOutcome::Unsupported
            };
        }
        Ok(ret_prop) if ret_prop != prop => {
            return ClipboardImageOutcome::Failed(
                "unexpected X11 property in image/png reply".into(),
            );
        }
        Ok(_) => {}
        Err(err) => return err,
    }

    // 3. Peek response property to handle either direct transfer or ICCCM `INCR` handshake.
    let Ok(peek) = conn
        .get_property(false, win, prop, AtomEnum::ANY, 0, 0)
        .map_err(ReplyError::from)
        .and_then(|c| c.reply())
    else {
        return ClipboardImageOutcome::Failed("X11 image property peek failed".into());
    };
    if peek.type_ == 0 {
        let _ = conn.delete_property(win, prop);
        let _ = conn.flush();
        return ClipboardImageOutcome::Empty;
    }

    if atoms.incr != 0 && peek.type_ == atoms.incr {
        // Delete the INCR property (reading its optional 32-bit lower-bound size hint) to start
        // the chunked transfer handshake.
        let mut assembler = ImageIncrAssembler::new(atoms.image_png, max_bytes);
        if let Ok(hint_reply) = conn
            .get_property(true, win, prop, AtomEnum::ANY, 0, 1)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            && hint_reply.format == 32
            && hint_reply.value.len() >= 4
        {
            let hint = u32::from_ne_bytes([
                hint_reply.value[0],
                hint_reply.value[1],
                hint_reply.value[2],
                hint_reply.value[3],
            ]) as usize;
            if let Err(err) = assembler.check_size_hint(hint) {
                let _ = conn.flush();
                return err;
            }
        }
        let _ = conn.flush();

        let total_deadline = Instant::now() + INCR_TOTAL_TIMEOUT;
        let mut chunk_deadline = Instant::now() + INCR_CHUNK_TIMEOUT;
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
                return ClipboardImageOutcome::Failed("clipboard image transfer cancelled".into());
            }
            let now = Instant::now();
            let effective_deadline = total_deadline.min(chunk_deadline);
            let Some(rem) = effective_deadline.checked_duration_since(now) else {
                let _ = conn.delete_property(win, prop);
                let _ = conn.flush();
                return ClipboardImageOutcome::Timeout;
            };
            let Ok(ev) = conn.poll_for_event() else {
                return ClipboardImageOutcome::Failed("X11 INCR connection error".into());
            };
            match ev {
                Some(Event::PropertyNotify(e))
                    if e.window == win && e.atom == prop && e.state == Property::NEW_VALUE =>
                {
                    let budget = max_bytes.saturating_sub(assembler.len());
                    let (ty, fmt, chunk) =
                        match read_x11_property_bounded(&conn, win, prop, budget, true) {
                            Ok(data) => data,
                            Err(ClipboardImageOutcome::Oversized { .. }) => {
                                return ClipboardImageOutcome::Oversized {
                                    limit_bytes: max_bytes,
                                };
                            }
                            Err(err) => return err,
                        };
                    match assembler.push_chunk(ty, fmt, &chunk) {
                        Ok(false) => return assembler.finish(),
                        Ok(true) => {
                            chunk_deadline = Instant::now() + INCR_CHUNK_TIMEOUT;
                        }
                        Err(err) => return err,
                    }
                }
                Some(_) => continue,
                None => {
                    // SAFETY: `pfd` borrows the worker's live X11 socket descriptor.
                    let rc = unsafe { poll(&mut pfd, 1, rem.as_millis().clamp(1, 20) as c_int) };
                    if rc < 0
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {
                        continue;
                    }
                    if rc < 0 {
                        let _ = conn.delete_property(win, prop);
                        let _ = conn.flush();
                        return ClipboardImageOutcome::Failed("X11 INCR poll error".into());
                    }
                }
            }
        }
    }

    if peek.type_ != atoms.image_png || peek.format != 8 {
        let _ = conn.delete_property(win, prop);
        let _ = conn.flush();
        return ClipboardImageOutcome::Unsupported;
    }
    match read_x11_property_bounded(&conn, win, prop, max_bytes, true) {
        Ok((_, _, bytes)) if bytes.is_empty() => ClipboardImageOutcome::Empty,
        Ok((_, _, bytes)) => ClipboardImageOutcome::Image(ClipboardImage::Png(bytes)),
        Err(err) => err,
    }
}

struct PendingDrop {
    source: c_ulong,
    reply: c_ulong,
    deadline: std::time::Instant,
    retries: u8,
}

pub(super) struct X11Window {
    display: Option<XDisplay>,
    dpy: Ptr,
    screen: c_int,
    win: c_ulong,
    parent: c_ulong,
    root_win: c_ulong,
    gc: Ptr,
    visual: Ptr,
    depth: c_uint,
    colormap: c_ulong,
    scale_state: ScaleState,
    refresh_hz: f64,
    /// Last observed parent window dimensions (embedded windows only) so we follow genuine parent
    /// resizes while ignoring stale queued `ConfigureNotify` payloads that reflect unchanged parent
    /// geometry after a host `set_size` (preserving stale-event protection without permanently latching).
    /// Authoritative X11 map state (`None` until first `MapNotify`/`UnmapNotify`/`VisibilityNotify`).
    mapped: Option<bool>,
    /// Authoritative X11 `VisibilityNotify` state (`Some(true)` when `VisibilityFullyObscured`).
    visibility_obscured: Option<bool>,
    last_parent_size: Option<(u32, u32)>,
    /// Last dimensions actually applied to `self.win` via `XResizeWindow` (or at window creation).
    applied_win_size: (u32, u32),
    /// Deferred child `XResizeWindow` target applied atomically on GPU/CPU present (R2).
    pending_win_resize: Option<(u32, u32)>,
    /// True while an explicit host `resize()` is staged in `pending_win_resize` and has not yet
    /// presented or been matched by the parent window (prevents earlier WM `ConfigureNotify`
    /// events from clobbering a newer pending host size).
    pending_host_resize: bool,
    /// Newest host-issued embedded `resize()` target and timestamp for lagging-echo filtering.
    host_target_size: Option<((u32, u32), std::time::Instant)>,
    /// Superseded recent host-issued sizes within the short echo window so lagging parent
    /// `ConfigureNotify` events arriving after a newer size presented do not bounce the child back.
    recent_host_sizes: Vec<((u32, u32), std::time::Instant)>,
    /// Parent size observed while `pending_host_resize` was active, re-evaluated once flushed so
    /// a genuine host drag during the pending window is never permanently lost.
    deferred_parent_resize: Option<(u32, u32)>,
    cur_w: u32,
    cur_h: u32,
    wake: Arc<WakeFd>,
    bgra: Vec<u8>,
    clipboard: Option<String>,
    atom_clipboard: c_ulong,
    atom_utf8: c_ulong,
    atom_text_plain_utf8: c_ulong,
    atom_image_png: c_ulong,
    atom_incr: c_ulong,
    atom_targets: c_ulong,
    atom_atom: c_ulong,
    atom_prop: c_ulong,
    atom_rm: c_ulong,
    atom_xsettings_sel: c_ulong,
    atom_xsettings_settings: c_ulong,
    atom_manager: c_ulong,
    xsettings_owner: c_ulong,
    atom_workarea: c_ulong,
    atom_net_wm_name: c_ulong,
    atom_wm_protocols: c_ulong,
    atom_wm_delete: c_ulong,
    atom_wm_take_focus: c_ulong,
    atom_xembed: c_ulong,
    atom_strut_partial: c_ulong,
    atom_strut: c_ulong,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    bg_color: [u8; 4],
    last_bg_pixel: Option<c_ulong>,
    standalone: bool,
    resizable: bool,
    maximizable: bool,
    resize_limits: super::WindowResizeLimits,
    dock_monitor_rect: (i32, i32, u32, u32),
    dock_root_size: (u32, u32),
    pending_dock_resize: Option<(u32, u32)>,
    xdnd: XdndAtoms,
    xdnd_extra_uris: [c_ulong; 4],
    xdnd_proxy_atom: c_ulong,
    xdnd_proxy_win: c_ulong,
    xdnd_proxy_owner: c_ulong,
    xdnd_proxy_set_aware: bool,
    xdnd_src: c_ulong,
    xdnd_offer_atom: c_ulong,
    xdnd_entered: bool,
    pending_drop: Option<PendingDrop>,
    xdnd_cached_paths: Vec<String>,
    xdnd_peeked: bool,
    xdnd_hover: Option<(f32, f32)>,
    queued: NativeInputQueue,
    pub(super) cur_cursor: c_ulong,
    last_cursor: Option<NativeCursor>,
    last_input_time: u32,
    last_pos: (f32, f32),
    buttons_down: NativeButtons,
    last_press: Option<matari_audio_drag_and_drop::X11PointerEvent>,
    x11rb_conn: Option<Box<x11rb::rust_connection::RustConnection>>,
    outbound_drag: Option<matari_audio_drag_and_drop::X11Session>,
    outbound_drag_lmb_released: bool,
    disconnected: bool,
    close_pending: bool,
    destroyed: bool,
    display_closed: bool,
    keys: crate::keys::KeyGate,
    mod_tracker: X11ModTracker,
    pending_repeat_key: Option<(c_uint, c_ulong)>,
    // Checked XCB dispatcher over `dpy` (keeps Xlib owning events; zero `XSetErrorHandler`)
    xcb: Option<XcbChecked>,
    // Optional runtime-loaded XInput2 2.2 smooth scroll state
    xi2_opcode: c_int,
    xi2_scroll: Option<Xi2ScrollState>,
    // MIT-SHM double-buffered state (`XShmCompletionEvent` completion tracking)
    shm_fns: Option<XShmFns>,
    shm_bufs: [Option<XShmBuffer>; 2],
    next_shm_slot: usize,
    shm_damage: CpuSlotDamageTracker<2>,
    shm_completion_event_type: Option<c_int>,
    shm_disabled: bool,
    // Non-SHM fallback persistent backing state
    bgra_size: (u32, u32),
    bgra_damage: CpuSlotDamageTracker<1>,
    // Cached XRandR CRTC table for lightweight monitor refresh-rate tracking on moves
    xrandr_crtcs: Vec<X11CrtcRefresh>,
    xrandr_event_base: Option<c_int>,
    // Per-present counters (inspected by Xvfb partial-present tests)
    #[allow(dead_code)]
    last_present_converted_pixels: usize,
    #[allow(dead_code)]
    last_present_blitted_pixels: usize,
    #[allow(dead_code)]
    last_present_rect_count: usize,
    #[allow(dead_code)]
    present_xsync_count: usize,
    // XIM/XIC IME state
    xim: Ptr,
    xic: Ptr,
    ime_state: *mut X11ImeState,
    // Resolved libX11 symbols
    fns: XlibFns,
}

impl std::fmt::Debug for X11Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11Window")
            .field("win", &self.win)
            .field("scale", &self.scale_state.effective())
            .field("refresh_hz", &self.refresh_hz)
            .finish()
    }
}

impl X11Window {
    fn flush(&self) {
        // The Xlib display remains live through final window teardown.
        unsafe { (self.fns.flush)(self.dpy) };
    }

    pub(super) fn open_with_options(
        parent_xid: u32,
        w: u32,
        h: u32,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        let is_override_redirect =
            parent_xid == 0 && options.dock.is_none() && options.override_redirect;
        let is_standalone = parent_xid == 0
            && options.dock.is_none()
            && !is_override_redirect
            && options.kind == super::TopLevelKind::Standalone;
        let mut win = Self::open_inner(
            parent_xid,
            (0, 0),
            w,
            h,
            parent_xid == 0 && options.backdrop >= crate::Backdrop::Translucent,
            options.dock.as_ref(),
            is_standalone,
            is_override_redirect,
        )?;
        win.standalone = is_standalone;
        win.resizable = options.resizable;
        win.maximizable = options.maximizable;
        win.resize_limits = options.limits;
        if parent_xid == 0 && options.backdrop != crate::Backdrop::Opaque {
            let _ = win.set_backdrop(options.backdrop);
        }
        win.apply_background_color();
        if is_standalone {
            if options.resizable && !options.maximizable {
                win.disable_maximize();
            }
            win.apply_standalone_size_hints();
        }
        Ok(win)
    }
    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
    }
    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        if self.destroyed || self.disconnected {
            return self.granted_backdrop;
        }
        if self.depth < 32 {
            self.granted_backdrop = crate::Backdrop::Opaque;
            return crate::Backdrop::Opaque;
        }
        let granted = crate::Backdrop::grant(requested, self.window_caps());
        let blur = self.intern(b"_KDE_NET_WM_BLUR_BEHIND_REGION\0");
        if blur != 0 {
            if granted == crate::Backdrop::Frosted
                && let Some(cp) = self.fns.change_prop
            {
                unsafe { cp(self.dpy, self.win, blur, 6, 32, 0, null(), 0) };
            } else if granted != crate::Backdrop::Frosted
                && let Some(dp) = self.fns.delete_prop
            {
                unsafe { dp(self.dpy, self.win, blur) };
            }
            self.flush();
        }
        self.granted_backdrop = granted;
        self.apply_background_color();
        granted
    }

    fn init_xim(
        fns: &XlibFns,
        dpy: Ptr,
        win: c_ulong,
        ime_state: *mut X11ImeState,
        xcb: Option<&XcbChecked>,
        parent: c_ulong,
    ) -> (Ptr, Ptr) {
        let (Some(open_im), Some(create_ic)) = (fns.open_im, fns.create_ic) else {
            return (null_mut(), null_mut());
        };
        let _xim_guard = X11_XIM_LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let xim = unsafe { open_im(dpy, null_mut(), null_mut(), null_mut()) };
        if xim.is_null() {
            return (null_mut(), null_mut());
        }

        let mut callback_style: Option<c_ulong> = None;
        if let Some(giv) = fns.get_im_values {
            let mut styles: *mut XimStyles = null_mut();
            let err = unsafe {
                giv(
                    xim,
                    c"queryInputStyle".as_ptr(),
                    &mut styles as *mut *mut XimStyles,
                    null::<c_void>(),
                )
            };
            if err.is_null() && !styles.is_null() {
                unsafe {
                    let s = &*styles;
                    if s.count_styles > 0 && !s.supported_styles.is_null() {
                        let list = std::slice::from_raw_parts(
                            s.supported_styles,
                            usize::from(s.count_styles),
                        );
                        for candidate in [
                            XIM_PREEDIT_CALLBACKS | XIM_STATUS_NOTHING,
                            XIM_PREEDIT_CALLBACKS | XIM_STATUS_NONE,
                        ] {
                            if list.contains(&candidate) {
                                callback_style = Some(candidate);
                                break;
                            }
                        }
                    }
                    if let Some(xf) = fns.xfree {
                        xf(styles.cast());
                    }
                }
            }
        }

        // Verify embedded `win` is still alive via checked XCB right before `XCreateIC`, because
        // libX11's internal `XCreateIC` calls `XGetWindowAttributes(dpy, client_window)`.
        if parent != 0 && xcb.is_some_and(|x| x.get_geometry(win as u32).is_none()) {
            if let Some(cim) = fns.close_im {
                unsafe { cim(xim) };
            }
            return (null_mut(), null_mut());
        }
        let mut xic = null_mut();
        if let Some(style) = callback_style
            && let Some(va) = fns.va_create_nested_list
        {
            let start_cb = XimCallback {
                client_data: ime_state.cast(),
                callback: Some(unsafe {
                    std::mem::transmute::<
                        unsafe extern "C" fn(Ptr, Ptr, Ptr) -> c_int,
                        unsafe extern "C" fn(Ptr, Ptr, Ptr),
                    >(xim_preedit_start)
                }),
            };
            let done_cb = XimCallback {
                client_data: ime_state.cast(),
                callback: Some(xim_preedit_done),
            };
            let draw_cb = XimCallback {
                client_data: ime_state.cast(),
                callback: Some(xim_preedit_draw),
            };
            let caret_cb = XimCallback {
                client_data: ime_state.cast(),
                callback: Some(xim_preedit_caret),
            };
            let preedit_attr = unsafe {
                va(
                    0,
                    c"preeditStartCallback".as_ptr(),
                    &start_cb as *const XimCallback,
                    c"preeditDoneCallback".as_ptr(),
                    &done_cb as *const XimCallback,
                    c"preeditDrawCallback".as_ptr(),
                    &draw_cb as *const XimCallback,
                    c"preeditCaretCallback".as_ptr(),
                    &caret_cb as *const XimCallback,
                    null::<c_void>(),
                )
            };
            if !preedit_attr.is_null() {
                xic = unsafe {
                    create_ic(
                        xim,
                        c"inputStyle".as_ptr(),
                        style,
                        c"clientWindow".as_ptr(),
                        win,
                        c"focusWindow".as_ptr(),
                        win,
                        c"preeditAttributes".as_ptr(),
                        preedit_attr,
                        null::<c_void>(),
                    )
                };
                if let Some(xf) = fns.xfree {
                    unsafe { xf(preedit_attr) };
                }
            }
        }
        if xic.is_null() {
            for fallback_style in [
                XIM_PREEDIT_NOTHING | XIM_STATUS_NOTHING,
                XIM_PREEDIT_NOTHING | XIM_STATUS_NONE,
            ] {
                xic = unsafe {
                    create_ic(
                        xim,
                        c"inputStyle".as_ptr(),
                        fallback_style,
                        c"clientWindow".as_ptr(),
                        win,
                        c"focusWindow".as_ptr(),
                        win,
                        null::<c_void>(),
                    )
                };
                if !xic.is_null() {
                    break;
                }
            }
        }
        (xim, xic)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        parent_xid: u32,
        mut pos: (i32, i32),
        mut w: u32,
        mut h: u32,
        argb32: bool,
        dock: Option<&crate::shell::DockOptions>,
        logical_size: bool,
        override_redirect: bool,
    ) -> Result<Self, WindowError> {
        let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 1) };
        if lib.is_null() {
            return Err(WindowError::LibraryUnavailable("libX11.so.6"));
        }
        let fns = match unsafe { XlibFns::load(lib) } {
            Ok(fns) => fns,
            Err(err) => {
                unsafe { dlclose(lib) };
                return Err(err);
            }
        };

        let dpy = unsafe { (fns.open_dpy)(null()) };
        if dpy.is_null() {
            unsafe { dlclose(lib) };
            return Err(WindowError::DisplayOpenFailed);
        }
        let display = XDisplay {
            lib,
            dpy,
            close: fns.close_dpy,
        };
        // Load checked XCB dispatcher immediately after `XOpenDisplay`, BEFORE any `parent`
        // query, window creation, `select_input`, or flush so concurrent host parent destruction
        // never trips Xlib's default `exit(1)` error handler (and never mutates `XSetErrorHandler`).
        let xcb = XcbChecked::load(dpy);
        let screen = unsafe { (fns.default_screen)(dpy) };
        let default_depth =
            c_uint::try_from(unsafe { (fns.default_depth)(dpy, screen) }).unwrap_or(24);
        let (mut depth, mut visual, mut colormap) = (
            default_depth,
            unsafe { (fns.default_visual)(dpy, screen) },
            0 as c_ulong,
        );
        let parent = c_ulong::from(parent_xid);
        let root_win = unsafe { (fns.default_root)(dpy) };
        let intern = |name: &[u8]| {
            fns.intern_atom
                .map_or(0, |f| unsafe { f(dpy, name.as_ptr().cast(), 0) })
        };
        let (
            atom_clipboard,
            atom_utf8,
            atom_text_plain_utf8,
            atom_image_png,
            atom_incr,
            atom_targets,
            atom_atom,
            atom_prop,
            atom_rm,
        ) = (
            intern(b"CLIPBOARD\0"),
            intern(b"UTF8_STRING\0"),
            intern(b"text/plain;charset=utf-8\0"),
            intern(b"image/png\0"),
            intern(b"INCR\0"),
            intern(b"TARGETS\0"),
            intern(b"ATOM\0"),
            intern(b"MORF_CLIPBOARD\0"),
            intern(b"RESOURCE_MANAGER\0"),
        );
        let xsettings_sel_name = format!("_XSETTINGS_S{screen}\0");
        let (atom_xsettings_sel, atom_xsettings_settings, atom_manager) = (
            intern(xsettings_sel_name.as_bytes()),
            intern(b"_XSETTINGS_SETTINGS\0"),
            intern(b"MANAGER\0"),
        );
        let os_dpi = discover_x11_dpi(
            dpy,
            screen,
            root_win,
            atom_rm,
            xcb.as_ref(),
            &intern,
            fns.rm_string,
        );
        let scale = os_dpi;
        if parent == 0 && logical_size {
            w = (f64::from(w) * scale).round().max(1.0) as u32;
            h = (f64::from(h) * scale).round().max(1.0) as u32;
        }
        let xrandr_crtcs = query_xrandr_crtcs(dpy, root_win);
        let refresh_hz = xrandr_crtcs.first().map_or(60.0, |&(_, hz)| hz);
        let (
            atom_workarea,
            atom_net_wm_name,
            atom_wm_protocols,
            atom_wm_delete,
            atom_wm_take_focus,
            atom_xembed,
            atom_xembed_info,
        ) = (
            intern(b"_NET_WORKAREA\0"),
            intern(b"_NET_WM_NAME\0"),
            intern(b"WM_PROTOCOLS\0"),
            intern(b"WM_DELETE_WINDOW\0"),
            intern(b"WM_TAKE_FOCUS\0"),
            intern(b"_XEMBED\0"),
            intern(b"_XEMBED_INFO\0"),
        );
        let (atom_strut_partial, atom_strut) = (
            intern(b"_NET_WM_STRUT_PARTIAL\0"),
            intern(b"_NET_WM_STRUT\0"),
        );
        let xdnd = XdndAtoms {
            aware: intern(b"XdndAware\0"),
            enter: intern(b"XdndEnter\0"),
            pos: intern(b"XdndPosition\0"),
            leave: intern(b"XdndLeave\0"),
            drop_ev: intern(b"XdndDrop\0"),
            status: intern(b"XdndStatus\0"),
            finished: intern(b"XdndFinished\0"),
            selection: intern(b"XdndSelection\0"),
            copy: intern(b"XdndActionCopy\0"),
            uri_list: intern(b"text/uri-list\0"),
        };
        let xdnd_extra_uris = [
            intern(b"x-special/gnome-copied-files\0"),
            intern(b"text/plain;charset=utf-8\0"),
            intern(b"UTF8_STRING\0"),
            intern(b"text/plain\0"),
        ];
        let xdnd_proxy_atom = intern(b"XdndProxy\0");
        let (mut dock_options, mut dock_reserved, mut dock_monitor_rect, mut dock_root_size) =
            (None, false, (0, 0, w, h), (w, h));
        let mut dock_struts: Option<([u32; 12], Option<[u32; 4]>)> = None;
        if parent == 0
            && let Some(opts) = dock
        {
            let mut clamped =
                crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
            clamped.namespace = opts.namespace.clone();
            if let Some(ga) = fns.get_attrs {
                let mut rattrs: XWindowAttributes = unsafe { std::mem::zeroed() };
                if unsafe { ga(dpy, root_win, &mut rattrs) } != 0
                    && rattrs.width > 0
                    && rattrs.height > 0
                {
                    dock_root_size = (rattrs.width as u32, rattrs.height as u32);
                }
            }
            let monitors = query_xrandr_monitors(dpy, root_win);
            let monitor_rects: Vec<(i32, i32, u32, u32)> =
                monitors.iter().map(|m| m.rect).collect();
            dock_monitor_rect = clamped
                .output
                .as_deref()
                .and_then(|name| monitors.iter().find(|m| m.name == name))
                .or_else(|| monitors.iter().find(|m| m.primary))
                .or_else(|| monitors.first())
                .map_or((0, 0, dock_root_size.0, dock_root_size.1), |m| m.rect);
            let wm_supports_strut = wm_supports_atom(
                dpy,
                root_win,
                fns.get_win_prop,
                fns.xfree,
                intern(b"_NET_SUPPORTED\0"),
                atom_strut_partial,
            );
            if wm_supports_strut
                && let Ok(((px, py, pw, ph), partial, legacy_strut)) =
                    super::dock::x11_dock_geometry_and_strut(
                        clamped.edge,
                        clamped.thickness_px,
                        scale,
                        dock_monitor_rect,
                        &monitor_rects,
                        dock_root_size,
                        true,
                    )
            {
                pos = (px, py);
                w = pw;
                h = ph;
                dock_reserved = true;
                dock_struts = Some((partial, legacy_strut));
            } else {
                let (px, py, pw, ph) = super::dock::x11_fallback_dock_rect(
                    clamped.edge,
                    clamped.thickness_px,
                    scale,
                    dock_monitor_rect,
                );
                pos = (px, py);
                w = pw;
                h = ph;
            }
            dock_options = Some(clamped);
        }
        let mut parent_depth_visual: Option<(c_int, Ptr)> = None;
        let root = if parent != 0 {
            let Some(xcb_ref) = xcb.as_ref() else {
                return Err(WindowError::LibraryUnavailable("libX11-xcb.so.1"));
            };
            // Checked XCB queries against `parent` so a concurrently destroyed DAW parent window
            // returns `Err(WindowCreateFailed)` instead of triggering Xlib's `exit(1)` handler.
            let Some((p_depth, pw, ph)) = xcb_ref.get_geometry_with_depth(parent as u32) else {
                return Err(WindowError::WindowCreateFailed);
            };
            if pw > 0 && ph > 0 {
                (w, h) = (pw, ph);
            }
            let Some(p_visual_id) = xcb_ref.get_window_attributes_visual(parent as u32) else {
                return Err(WindowError::WindowCreateFailed);
            };
            // Resolve `Visual*` purely client-side via `XGetVisualInfo` (no X11 wire round-trip).
            let mut p_visual: Ptr = null_mut();
            if p_visual_id != 0
                && let (Some(gvi), Some(xf)) = (fns.get_visual_info, fns.xfree)
            {
                let mut tmpl: XVisualInfo = unsafe { std::mem::zeroed() };
                tmpl.visualid = c_ulong::from(p_visual_id);
                let mut nitems: c_int = 0;
                let list = unsafe {
                    gvi(dpy, 1 /* VisualIDMask */, &mut tmpl, &mut nitems)
                };
                if !list.is_null() {
                    if nitems > 0 {
                        p_visual = unsafe { (*list).visual };
                    }
                    unsafe { xf(list.cast()) };
                }
            }
            parent_depth_visual = Some((c_int::from(p_depth), p_visual));
            parent
        } else {
            root_win
        };
        let cm_name = format!("_NET_WM_CM_S{screen}\0");
        let cm_atom = intern(cm_name.as_bytes());
        let has_cm = cm_atom != 0
            && fns
                .get_sel_owner
                .is_some_and(|gso| unsafe { gso(dpy, cm_atom) } != 0);
        let want_argb32 = x11_want_argb32(parent, argb32, has_cm);
        let win = if parent != 0 {
            let xcb_ref = xcb.as_ref().expect("xcb checked above for embedded parent");
            let x16 = pos.0.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let y16 = pos.1.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            let w16 = w.clamp(1, u32::from(u16::MAX)) as u16;
            let h16 = h.clamp(1, u32::from(u16::MAX)) as u16;
            let create_simple_checked = |xcb_ref: &XcbChecked| -> c_ulong {
                xcb_ref
                    .create_window_checked(
                        0, // XCB_COPY_FROM_PARENT
                        root as u32,
                        x16,
                        y16,
                        w16,
                        h16,
                        0, // XCB_COPY_FROM_PARENT
                        XCB_CW_BIT_GRAVITY | XCB_CW_EVENT_MASK,
                        &[1, 0x0063_807F],
                    )
                    .map_or(0, c_ulong::from)
            };
            match select_embedded_visual_policy(parent_depth_visual) {
                EmbeddedVisualPolicy::InheritParent {
                    depth: parent_depth,
                    visual: parent_visual,
                } => {
                    depth = parent_depth;
                    visual = parent_visual;
                    create_simple_checked(xcb_ref)
                }
                EmbeddedVisualPolicy::Explicit24BitTrueColor => {
                    let target_visual_info = fns.match_visual.and_then(|mv| {
                        let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                        (unsafe { mv(dpy, screen, 24, 4, &mut vi) } != 0 && !vi.visual.is_null())
                            .then_some((vi.visual, vi.visualid as u32))
                    });
                    let fallback_simple = |depth: &mut c_uint, visual: &mut Ptr| -> c_ulong {
                        if let Some((p_depth, p_visual)) = parent_depth_visual {
                            if p_depth > 0 {
                                *depth = p_depth as c_uint;
                            }
                            if !p_visual.is_null() {
                                *visual = p_visual;
                            }
                        }
                        create_simple_checked(xcb_ref)
                    };
                    if let (Some(cc), Some((tv, tv_id))) = (fns.create_cmap, target_visual_info) {
                        let cmap = unsafe { cc(dpy, root_win, tv, 0) };
                        if cmap != 0 {
                            colormap = cmap;
                            (depth, visual) = (24, tv);
                            // Flush Xlib so the server knows `colormap` before XCB references it.
                            unsafe { (fns.flush)(dpy) };
                            xcb_ref
                                .create_window_checked(
                                    24,
                                    root as u32,
                                    x16,
                                    y16,
                                    w16,
                                    h16,
                                    tv_id,
                                    XCB_CW_BACK_PIXEL
                                        | XCB_CW_BORDER_PIXEL
                                        | XCB_CW_BIT_GRAVITY
                                        | XCB_CW_EVENT_MASK
                                        | XCB_CW_COLORMAP,
                                    &[0, 0, 1, 0x0063_807F, colormap as u32],
                                )
                                .map_or(0, c_ulong::from)
                        } else {
                            fallback_simple(&mut depth, &mut visual)
                        }
                    } else {
                        fallback_simple(&mut depth, &mut visual)
                    }
                }
                EmbeddedVisualPolicy::DefaultSimple => create_simple_checked(xcb_ref),
            }
        } else {
            let create_explicit_visual = |target_depth: c_int,
                                          depth: &mut c_uint,
                                          visual: &mut Ptr,
                                          colormap: &mut c_ulong|
             -> Option<c_ulong> {
                let (cw, mv, cc) = (fns.create_window?, fns.match_visual?, fns.create_cmap?);
                let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                if unsafe { mv(dpy, screen, target_depth, 4, &mut vi) } == 0 || vi.visual.is_null()
                {
                    return None;
                }
                let cmap = unsafe { cc(dpy, root_win, vi.visual, 0) };
                if cmap == 0 {
                    return None;
                }
                *colormap = cmap;
                *depth = target_depth as c_uint;
                *visual = vi.visual;
                let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
                (
                    swa.colormap,
                    swa.border_pixel,
                    swa.bg_pixel,
                    swa.bit_gravity,
                ) = (*colormap, 0, 0, 1);
                Some(unsafe {
                    cw(
                        dpy,
                        root,
                        pos.0,
                        pos.1,
                        w,
                        h,
                        0,
                        target_depth,
                        1,
                        *visual,
                        X11_CREATE_WINDOW_ATTR_MASK,
                        &mut swa,
                    )
                })
            };
            match select_standalone_visual_policy(want_argb32, depth) {
                StandaloneVisualPolicy::WantArgb32 => {
                    create_explicit_visual(32, &mut depth, &mut visual, &mut colormap)
                        .or_else(|| {
                            (!matches!(depth, 24 | 32))
                                .then(|| {
                                    create_explicit_visual(
                                        24,
                                        &mut depth,
                                        &mut visual,
                                        &mut colormap,
                                    )
                                })
                                .flatten()
                        })
                        .unwrap_or_else(|| unsafe {
                            (fns.create_win)(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                        })
                }
                StandaloneVisualPolicy::Explicit24BitTrueColor => {
                    create_explicit_visual(24, &mut depth, &mut visual, &mut colormap)
                        .unwrap_or_else(|| unsafe {
                            (fns.create_win)(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                        })
                }
                StandaloneVisualPolicy::InheritRoot => unsafe {
                    (fns.create_win)(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                },
            }
        };
        if win == 0 {
            if colormap != 0
                && let Some(fc) = fns.free_cmap
            {
                unsafe { fc(dpy, colormap) };
            }
            return Err(WindowError::WindowCreateFailed);
        }
        if parent == 0 {
            let mut attr_mask: c_ulong = 0;
            let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
            if colormap == 0 {
                swa.bit_gravity = 1;
                attr_mask |= 0x10;
            }
            if override_redirect {
                // Override-redirect popup: unmanaged by WM, NEVER takes active `XGrabPointer`.
                swa.override_redirect = 1;
                attr_mask |= c_ulong::from(XCB_CW_OVERRIDE_REDIRECT);
            }
            if attr_mask != 0
                && let Some(ca) = fns.change_attrs
            {
                unsafe { ca(dpy, win, attr_mask, &mut swa) };
            }
            if override_redirect && let Some(cp) = fns.change_prop {
                let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
                let (wtype, popup_ty) = (
                    intern(b"_NET_WM_WINDOW_TYPE\0"),
                    intern(b"_NET_WM_WINDOW_TYPE_POPUP_MENU\0"),
                );
                if wtype != 0 && popup_ty != 0 {
                    unsafe {
                        cp(
                            dpy,
                            win,
                            wtype,
                            atom_ty,
                            32,
                            0,
                            (&popup_ty as *const c_ulong).cast(),
                            1,
                        )
                    };
                }
            }
        }
        let xdnd_proxy_win = if parent != 0 {
            let pw = unsafe { (fns.create_win)(dpy, root_win, -100, -100, 1, 1, 0, 0, 0) };
            if pw != 0
                && xdnd.aware != 0
                && let Some(cp) = fns.change_prop
            {
                let ver: c_ulong = 5;
                let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
                unsafe {
                    cp(
                        dpy,
                        pw,
                        xdnd.aware,
                        atom_ty,
                        32,
                        0,
                        (&ver as *const c_ulong).cast(),
                        1,
                    );
                    if xdnd_proxy_atom != 0 {
                        cp(
                            dpy,
                            pw,
                            xdnd_proxy_atom,
                            33,
                            32,
                            0,
                            (&pw as *const c_ulong).cast(),
                            1,
                        );
                    }
                }
            }
            pw
        } else {
            0
        };
        if xdnd.aware != 0 {
            let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
            if parent != 0 {
                if let Some(xcb_ref) = xcb.as_ref() {
                    let _ = xcb_ref.replace_property_u32_checked(
                        win as u32,
                        xdnd.aware as u32,
                        atom_ty as u32,
                        &[5],
                    );
                }
            } else if let Some(cp) = fns.change_prop {
                let ver: c_ulong = 5;
                unsafe {
                    cp(
                        dpy,
                        win,
                        xdnd.aware,
                        atom_ty,
                        32,
                        0,
                        (&ver as *const c_ulong).cast(),
                        1,
                    )
                };
            }
        }
        if parent == 0
            && !override_redirect
            && atom_wm_protocols != 0
            && let Some(cp) = fns.change_prop
        {
            let mut protocols = [0 as c_ulong; 2];
            let mut count = 0usize;
            if atom_wm_delete != 0 {
                protocols[count] = atom_wm_delete;
                count += 1;
            }
            if atom_wm_take_focus != 0 {
                protocols[count] = atom_wm_take_focus;
                count += 1;
            }
            if count > 0 {
                // SAFETY: `dpy` and `win` are valid X11 handles; `protocols[..count]` holds `count`
                // format-32 `c_ulong` atoms as required by Xlib's LP64 `XChangeProperty` ABI.
                unsafe {
                    cp(
                        dpy,
                        win,
                        atom_wm_protocols,
                        if atom_atom != 0 { atom_atom } else { 4 },
                        32,
                        0,
                        protocols.as_ptr().cast(),
                        count as c_int,
                    )
                };
            }
        }
        if parent != 0
            && atom_xembed_info != 0
            && let Some(xcb_ref) = xcb.as_ref()
        {
            // XEmbed v0 with XEMBED_MAPPED (1 << 0) via checked XCB so concurrent parent
            // destruction never triggers Xlib's default error handler.
            let _ = xcb_ref.replace_property_u32_checked(
                win as u32,
                atom_xembed_info as u32,
                atom_xembed_info as u32,
                &[0, 1],
            );
        }
        if parent == 0 && dock_options.is_some() {
            let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
            if let Some(cp) = fns.change_prop {
                let motif = intern(b"_MOTIF_WM_HINTS\0");
                if motif != 0 {
                    let hints: [c_ulong; 5] = [2, 0, 0, 0, 0];
                    unsafe { cp(dpy, win, motif, motif, 32, 0, hints.as_ptr().cast(), 5) };
                }
                let (wm_state, above) =
                    (intern(b"_NET_WM_STATE\0"), intern(b"_NET_WM_STATE_ABOVE\0"));
                if dock_reserved {
                    let (wtype, dock_ty) = (
                        intern(b"_NET_WM_WINDOW_TYPE\0"),
                        intern(b"_NET_WM_WINDOW_TYPE_DOCK\0"),
                    );
                    if wtype != 0 && dock_ty != 0 {
                        unsafe {
                            cp(
                                dpy,
                                win,
                                wtype,
                                atom_ty,
                                32,
                                0,
                                (&dock_ty as *const c_ulong).cast(),
                                1,
                            )
                        };
                    }
                    let sticky = intern(b"_NET_WM_STATE_STICKY\0");
                    if wm_state != 0 && sticky != 0 && above != 0 {
                        let st: [c_ulong; 2] = [sticky, above];
                        unsafe { cp(dpy, win, wm_state, atom_ty, 32, 0, st.as_ptr().cast(), 2) };
                    }
                    if let Some((partial, legacy_strut)) = dock_struts {
                        let p32 = partial.map(c_ulong::from);
                        if atom_strut_partial != 0 {
                            unsafe {
                                cp(
                                    dpy,
                                    win,
                                    atom_strut_partial,
                                    6,
                                    32,
                                    0,
                                    p32.as_ptr().cast(),
                                    12,
                                )
                            };
                        }
                        if atom_strut != 0 {
                            if let Some(strut) = legacy_strut {
                                let s32 = strut.map(c_ulong::from);
                                unsafe {
                                    cp(dpy, win, atom_strut, 6, 32, 0, s32.as_ptr().cast(), 4)
                                };
                            } else if let Some(dp) = fns.delete_prop {
                                unsafe { dp(dpy, win, atom_strut) };
                            }
                        }
                    }
                } else {
                    let (wtype, util_ty) = (
                        intern(b"_NET_WM_WINDOW_TYPE\0"),
                        intern(b"_NET_WM_WINDOW_TYPE_UTILITY\0"),
                    );
                    if wtype != 0 && util_ty != 0 {
                        unsafe {
                            cp(
                                dpy,
                                win,
                                wtype,
                                atom_ty,
                                32,
                                0,
                                (&util_ty as *const c_ulong).cast(),
                                1,
                            )
                        };
                    }
                    if wm_state != 0 && above != 0 {
                        unsafe {
                            cp(
                                dpy,
                                win,
                                wm_state,
                                atom_ty,
                                32,
                                0,
                                (&above as *const c_ulong).cast(),
                                1,
                            )
                        };
                    }
                    set_fallback_position_hints(
                        dpy,
                        win,
                        fns.set_wm_normal_hints,
                        (pos.0, pos.1, w, h),
                    );
                }
            }
            if let Some(mrw) = fns.move_resize_win {
                unsafe { mrw(dpy, win, pos.0, pos.1, w, h) };
            }
        }
        // For embedded windows, create the GC on `root_win` whenever depths match so GC creation
        // can never fail with `BadDrawable` if `parent` is concurrently destroyed.
        let gc_drawable = if parent != 0 && depth == default_depth && root_win != 0 {
            root_win
        } else {
            win
        };
        let gc = unsafe { (fns.create_gc)(dpy, gc_drawable, 0, null_mut()) };
        if gc.is_null() {
            if let Some(xcb_ref) = xcb.as_ref() {
                if xdnd_proxy_win != 0 {
                    let _ = xcb_ref.destroy_window_checked(xdnd_proxy_win as u32);
                }
                let _ = xcb_ref.destroy_window_checked(win as u32);
            } else {
                unsafe { (fns.destroy_win)(dpy, win) };
            }
            if colormap != 0
                && let Some(fc) = fns.free_cmap
            {
                unsafe { fc(dpy, colormap) };
            }
            return Err(WindowError::WindowCreateFailed);
        }
        if parent != 0 {
            let xcb_ref = xcb.as_ref().expect("xcb checked above for embedded parent");
            // Flush pending Xlib GC/atom requests before checked XCB operations on `parent`/`win`.
            unsafe { (fns.flush)(dpy) };
            let parent_ok = xcb_ref.select_input_checked(parent as u32, 0x0002_0000);
            let win_ok = parent_ok
                && xcb_ref.select_input_checked(win as u32, 0x0063_807F)
                && xcb_ref.map_window_checked(win as u32);
            if !win_ok {
                if xdnd_proxy_win != 0 {
                    let _ = xcb_ref.destroy_window_checked(xdnd_proxy_win as u32);
                }
                let _ = xcb_ref.destroy_window_checked(win as u32);
                unsafe { (fns.free_gc)(dpy, gc) };
                if colormap != 0
                    && let Some(fc) = fns.free_cmap
                {
                    unsafe { fc(dpy, colormap) };
                }
                return Err(WindowError::WindowCreateFailed);
            }
            unsafe { (fns.flush)(dpy) };
        } else {
            unsafe {
                (fns.select_input)(dpy, win, 0x0063_807F);
                if root_win != 0 && root_win != win {
                    // PropertyChangeMask | StructureNotifyMask (for RESOURCE_MANAGER + ICCCM MANAGER).
                    (fns.select_input)(dpy, root_win, 0x0042_0000);
                }
                (fns.map_win)(dpy, win);
                if let Some(xsync) = fns.sync {
                    xsync(dpy, 0);
                } else {
                    (fns.flush)(dpy);
                }
            }
        }
        let (xi2_opcode, xi2_scroll) =
            match init_xi2_for_window(&fns, dpy, win, xcb.as_ref(), parent) {
                Some((opcode, state)) => (opcode, Some(state)),
                None => (0, None),
            };
        // P1-02: Never enable MIT-SHM without `XSync` (a plain `XFlush` cannot establish server
        // completion on backpressure or when `XShmGetEventBase` is unavailable).
        let shm_fns = fns.sync.and_then(|_| XShmFns::open(dpy));
        let shm_completion_event_type = shm_fns.as_ref().and_then(|f| {
            let get_base = f.get_event_base?;
            // SAFETY: `dpy` is a live Xlib `Display` with MIT-SHM queried true.
            let base = unsafe { get_base(dpy) };
            (base >= 0).then_some(base)
        });
        let xrandr_event_base = xrandr_event_base(dpy, root_win);
        let ime_state = Box::into_raw(Box::new(X11ImeState::new()));
        let (xim, xic) = Self::init_xim(&fns, dpy, win, ime_state, xcb.as_ref(), parent);
        let mut this = Self {
            display: Some(display),
            dpy,
            screen,
            win,
            parent,
            root_win,
            gc,
            visual,
            depth,
            colormap,
            scale_state: ScaleState::new(os_dpi),
            refresh_hz,
            mapped: None,
            visibility_obscured: None,
            last_parent_size: None,
            applied_win_size: (w, h),
            pending_win_resize: None,
            pending_host_resize: false,
            host_target_size: None,
            recent_host_sizes: Vec::new(),
            deferred_parent_resize: None,
            cur_w: w,
            cur_h: h,
            wake: Arc::new(WakeFd::new()),
            bgra: Vec::new(),
            clipboard: None,
            atom_clipboard,
            atom_utf8,
            atom_text_plain_utf8,
            atom_image_png,
            atom_incr,
            atom_targets,
            atom_atom,
            atom_prop,
            atom_rm,
            atom_xsettings_sel,
            atom_xsettings_settings,
            atom_manager,
            xsettings_owner: 0,
            atom_workarea,
            atom_net_wm_name,
            atom_wm_protocols,
            atom_wm_delete,
            atom_wm_take_focus,
            atom_xembed,
            atom_strut_partial,
            atom_strut,
            dock_options,
            dock_reserved,
            granted_backdrop: crate::Backdrop::Opaque,
            bg_color: [0, 0, 0, 255],
            last_bg_pixel: None,
            standalone: false,
            resizable: true,
            maximizable: true,
            resize_limits: super::WindowResizeLimits::default(),
            dock_monitor_rect,
            dock_root_size,
            pending_dock_resize: None,
            xdnd,
            xdnd_extra_uris,
            xdnd_proxy_atom,
            xdnd_proxy_win,
            xdnd_proxy_owner: 0,
            xdnd_proxy_set_aware: false,
            xdnd_src: 0,
            xdnd_offer_atom: 0,
            xdnd_entered: false,
            pending_drop: None,
            xdnd_cached_paths: Vec::new(),
            xdnd_peeked: false,
            xdnd_hover: None,
            queued: NativeInputQueue::new(),
            cur_cursor: 0,
            last_cursor: None,
            last_input_time: 0,
            last_pos: (0.0, 0.0),
            buttons_down: NativeButtons::EMPTY,
            last_press: None,
            x11rb_conn: None,
            outbound_drag: None,
            outbound_drag_lmb_released: false,
            disconnected: false,
            close_pending: false,
            destroyed: false,
            display_closed: false,
            keys: if parent != 0 && parent != root_win {
                crate::keys::KeyGate::new_hosted()
            } else {
                crate::keys::KeyGate::default()
            },
            mod_tracker: X11ModTracker::default(),
            pending_repeat_key: None,
            xcb,
            xi2_opcode,
            xi2_scroll,
            shm_fns,
            shm_bufs: [None, None],
            next_shm_slot: 0,
            shm_damage: CpuSlotDamageTracker::new(),
            shm_completion_event_type,
            shm_disabled: false,
            bgra_size: (0, 0),
            bgra_damage: CpuSlotDamageTracker::new(),
            xrandr_crtcs,
            xrandr_event_base,
            last_present_converted_pixels: 0,
            last_present_blitted_pixels: 0,
            last_present_rect_count: 0,
            present_xsync_count: 0,
            xim,
            xic,
            ime_state,
            fns,
        };
        this.subscribe_xsettings_owner(None);
        if this.parent != 0 {
            if this.root_win != 0
                && this.root_win != this.parent
                && let Some(xcb) = &this.xcb
            {
                let _ = xcb.select_input_checked(this.root_win as u32, 0x0042_0000);
            }
            this.last_parent_size = this.query_window_geometry(this.parent);
            this.install_xdnd_proxy();
        }
        Ok(this)
    }

    fn intern(&self, name: &[u8]) -> c_ulong {
        self.fns
            .intern_atom
            .map_or(0, |ia| unsafe { ia(self.dpy, name.as_ptr().cast(), 0) })
    }
    fn top_level_ancestor(&self) -> c_ulong {
        let mut cur = if self.parent != 0 {
            self.parent
        } else {
            self.win
        };
        if let Some(xcb) = self.xcb.as_ref() {
            self.flush();
            for _ in 0..32 {
                let Some((r, p)) = xcb.query_tree_parent(cur as u32) else {
                    break;
                };
                if p == 0 || p == r {
                    break;
                }
                cur = c_ulong::from(p);
            }
            return cur;
        }
        if self.parent != 0 {
            // Never issue unchecked `XQueryTree` against an embedded DAW parent without XCB.
            return cur;
        }
        let Some(qt) = self.fns.query_tree else {
            return cur;
        };
        for _ in 0..32 {
            let (mut r, mut p, mut ch, mut n) = (0, 0, null_mut(), 0);
            if unsafe { qt(self.dpy, cur, &mut r, &mut p, &mut ch, &mut n) } == 0 {
                break;
            }
            if !ch.is_null()
                && let Some(xf) = self.fns.xfree
            {
                unsafe { xf(ch.cast()) };
            }
            if p == 0 || p == r {
                break;
            }
            cur = p;
        }
        cur
    }
    pub(super) fn window_caps(&self) -> crate::WindowCaps {
        let cm_name = format!("_NET_WM_CM_S{}\0", self.screen);
        let cm_atom = self.intern(cm_name.as_bytes());
        let has_cm = cm_atom != 0
            && self
                .fns
                .get_sel_owner
                .is_some_and(|gso| unsafe { gso(self.dpy, cm_atom) } != 0);
        let has_argb = has_cm
            && self.fns.match_visual.is_some_and(|mv| {
                let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                unsafe { mv(self.dpy, self.screen, 32, 4, &mut vi) != 0 }
            });
        let mut has_blur = false;
        if has_argb && let (Some(gwp), Some(xf)) = (self.fns.get_win_prop, self.fns.xfree) {
            let (sup, blur) = (
                self.intern(b"_NET_SUPPORTED\0"),
                self.intern(b"_KDE_NET_WM_BLUR_BEHIND_REGION\0"),
            );
            if sup != 0 && blur != 0 {
                let (mut ty, mut fmt, mut n, mut after, mut prop) = (0, 0, 0, 0, null_mut());
                if unsafe {
                    gwp(
                        self.dpy,
                        self.root_win,
                        sup,
                        0,
                        1024,
                        0,
                        4,
                        &mut ty,
                        &mut fmt,
                        &mut n,
                        &mut after,
                        &mut prop,
                    )
                } == 0
                    && !prop.is_null()
                {
                    if fmt == 32 && n > 0 {
                        has_blur = unsafe {
                            std::slice::from_raw_parts(prop.cast::<c_ulong>(), n as usize)
                        }
                        .contains(&blur);
                    }
                    unsafe { xf(prop.cast()) };
                }
            }
        }
        crate::WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: x11_backdrop_cap(has_argb, has_blur),
        }
    }
    /// Returns authoritative `(view_hidden, has_window, occlusion_bits)` for X11.
    ///
    /// Uninitialized windows (`mapped == None`, before the first `MapNotify`/`VisibilityNotify`)
    /// are NOT treated as authoritatively visible (`view_hidden = true`, `occlusion_bits = 0`).
    pub(super) const fn visibility_state(&self) -> (bool, bool, u64) {
        let has_window = !self.destroyed && !self.disconnected;
        if !has_window || !matches!(self.mapped, Some(true)) {
            return (true, has_window, 0);
        }
        let occlusion_bits = if matches!(self.visibility_obscured, Some(true)) {
            0
        } else {
            1 << 1
        };
        (false, true, occlusion_bits)
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        if self.destroyed || self.disconnected {
            return;
        }
        if visible {
            unsafe {
                (self.fns.map_win)(self.dpy, self.win);
                (self.fns.flush)(self.dpy);
            }
        } else if let Some(um) = self.fns.unmap_win {
            self.mapped = Some(false);
            self.visibility_obscured = None;
            unsafe {
                um(self.dpy, self.win);
                (self.fns.flush)(self.dpy);
            }
        }
    }
    pub(super) fn focus(&mut self, intent: &crate::UserIntent) -> bool {
        if self.destroyed || self.disconnected {
            return false;
        }
        let active = self.intern(b"_NET_ACTIVE_WINDOW\0");
        let user_time = self.intern(b"_NET_WM_USER_TIME\0");
        if user_time != 0
            && intent.time_ms() != 0
            && let Some(cp) = self.fns.change_prop
        {
            let t = c_ulong::from(intent.time_ms());
            unsafe {
                cp(
                    self.dpy,
                    self.win,
                    user_time,
                    6,
                    32,
                    0,
                    (&t as *const c_ulong).cast(),
                    1,
                )
            };
        }
        if active != 0
            && let Some(se) = self.fns.send_event
        {
            let mut cm = XClientMessageEvent {
                ev_type: 33,
                serial: 0,
                send_event: 1,
                display: self.dpy,
                window: self.win,
                message_type: active,
                format: 32,
                data: [1, c_long::from(intent.time_ms()), 0, 0, 0],
            };
            unsafe {
                se(
                    self.dpy,
                    self.root_win,
                    0,
                    0x0018_0000,
                    (&mut cm as *mut XClientMessageEvent).cast(),
                );
                (self.fns.flush)(self.dpy);
            }
            return true;
        }
        false
    }
    pub(super) fn open_top_level(
        &self,
        req: &crate::WindowRequest,
        intent: &crate::UserIntent,
    ) -> Result<(Self, crate::Backdrop), WindowError> {
        let caps = self.window_caps();
        let granted = crate::Backdrop::grant(req.backdrop, caps);
        let wa = self.work_area_for_scale(self.scale_factor()).unwrap_or((
            0,
            0,
            crate::FALLBACK_WORK_AREA.0,
            crate::FALLBACK_WORK_AREA.1,
        ));
        let mut ex = 0;
        let mut ey = 0;
        let mut ch = 0 as c_ulong;
        if let Some(tc) = self.fns.translate_coords {
            unsafe {
                tc(
                    self.dpy,
                    self.win,
                    self.root_win,
                    0,
                    0,
                    &mut ex,
                    &mut ey,
                    &mut ch,
                )
            };
        }
        let s = self.scale_factor();
        let ed_rect = (
            (f64::from(ex) / s).round() as i32,
            (f64::from(ey) / s).round() as i32,
            (f64::from(self.cur_w) / s).round() as u32,
            (f64::from(self.cur_h) / s).round() as u32,
        );
        let (lx, ly, lw, lh) = req.popup_rect(ed_rect, wa);
        let (px, py) = (
            (f64::from(lx) * s).round() as i32,
            (f64::from(ly) * s).round() as i32,
        );
        let (pw, ph) = crate::floating::physical_size((lw, lh), s);
        let mut child = Self::open_inner(
            0,
            (px, py),
            pw,
            ph,
            granted >= crate::Backdrop::Translucent,
            None,
            false,
            false,
        )?;
        child.set_scale(s);
        child.set_title(&req.title);
        let host_top = self.top_level_ancestor();
        if host_top != 0
            && let Some(stf) = child.fns.set_transient_for
        {
            unsafe { stf(child.dpy, child.win, host_top) };
        }
        if let Some(cp) = child.fns.change_prop {
            let (wtype, util) = (
                child.intern(b"_NET_WM_WINDOW_TYPE\0"),
                child.intern(b"_NET_WM_WINDOW_TYPE_UTILITY\0"),
            );
            if wtype != 0 && util != 0 {
                unsafe {
                    cp(
                        child.dpy,
                        child.win,
                        wtype,
                        4,
                        32,
                        0,
                        (&util as *const c_ulong).cast(),
                        1,
                    )
                };
            }
            let _ = child.set_backdrop(granted);
        }
        if let Some(snh) = child.fns.set_wm_normal_hints {
            let (min_pw, min_ph) = (
                (f64::from(req.min_size.0.max(1)) * s).round() as c_int,
                (f64::from(req.min_size.1.max(1)) * s).round() as c_int,
            );
            let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
            hints.flags = 1 << 4;
            (hints.min_w, hints.min_h) = (min_pw, min_ph);
            if !req.resizable {
                hints.flags |= 1 << 5;
                (hints.min_w, hints.min_h, hints.max_w, hints.max_h) =
                    (pw as c_int, ph as c_int, pw as c_int, ph as c_int);
            }
            unsafe { snh(child.dpy, child.win, &mut hints) };
        }
        let granted = child.granted_backdrop();
        if req.focus {
            let _ = child.focus(intent);
        }
        unsafe { (child.fns.flush)(child.dpy) };
        Ok((child, granted))
    }

    pub(super) fn set_resize_limits(&mut self, limits: super::WindowResizeLimits) {
        self.resize_limits = limits;
        if self.destroyed || self.disconnected {
            return;
        }
        self.apply_standalone_size_hints();
    }

    pub(super) fn content_logical_size(&self) -> (u32, u32) {
        let s = self.scale_factor();
        (
            (f64::from(self.cur_w.max(1)) / s).round().max(1.0) as u32,
            (f64::from(self.cur_h.max(1)) / s).round().max(1.0) as u32,
        )
    }

    fn apply_background_color(&mut self) {
        if self.destroyed || self.disconnected {
            return;
        }
        let pixel =
            x11_background_pixel(self.depth, self.granted_backdrop, self.bg_color) as c_ulong;
        if self.last_bg_pixel == Some(pixel) {
            return;
        }
        if let Some(xcb) = self.xcb.as_ref() {
            self.flush();
            if xcb.change_window_attributes_checked(
                self.win as u32,
                XCB_CW_BACK_PIXEL,
                &[pixel as u32],
            ) {
                self.last_bg_pixel = Some(pixel);
            }
            return;
        }
        if let Some(f) = self.fns.set_background {
            unsafe {
                f(self.dpy, self.win, pixel);
                (self.fns.flush)(self.dpy);
            }
            self.last_bg_pixel = Some(pixel);
        }
    }

    pub(super) fn set_background_color(&mut self, rgba: [u8; 4]) {
        self.bg_color = rgba;
        self.apply_background_color();
    }

    fn disable_maximize(&self) {
        let Some(cp) = self.fns.change_prop else {
            return;
        };
        let motif = self.intern(b"_MOTIF_WM_HINTS\0");
        if motif == 0 {
            return;
        }
        // MWM_HINTS_FUNCTIONS (1 << 0): resize | move | minimize | close (omit maximize).
        const MWM_HINTS_FUNCTIONS: c_ulong = 1 << 0;
        const FUNCS: c_ulong = (1 << 1) | (1 << 2) | (1 << 3) | (1 << 5);
        let hints: [c_ulong; 5] = [MWM_HINTS_FUNCTIONS, 0, FUNCS, 0, 0];
        unsafe {
            cp(
                self.dpy,
                self.win,
                motif,
                motif,
                32,
                0,
                hints.as_ptr().cast(),
                5,
            );
            (self.fns.flush)(self.dpy);
        }
    }

    fn apply_standalone_size_hints(&self) {
        let Some(snh) = self.fns.set_wm_normal_hints else {
            return;
        };
        let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
        if !self.resizable {
            let w = self.cur_w.max(1).min(i32::MAX as u32) as c_int;
            let h = self.cur_h.max(1).min(i32::MAX as u32) as c_int;
            hints.flags = (1 << 4) | (1 << 5); // PMinSize | PMaxSize
            hints.min_w = w;
            hints.min_h = h;
            hints.max_w = w;
            hints.max_h = h;
        } else {
            let scale = self.scale_factor();
            let to_phys = |v: u32| -> c_int {
                if v == 0 || v == u32::MAX {
                    0
                } else {
                    ((f64::from(v) * scale).round() as u32)
                        .max(1)
                        .min(i32::MAX as u32) as c_int
                }
            };
            let mut flags: c_long = 0;
            if let Some((min_w, min_h)) = self.resize_limits.min_size {
                let (pw, ph) = (to_phys(min_w), to_phys(min_h));
                if pw > 0 || ph > 0 {
                    flags |= 1 << 4; // PMinSize
                    hints.min_w = pw;
                    hints.min_h = ph;
                }
            }
            if let Some((max_w, max_h)) = self.resize_limits.max_size {
                let (pw, ph) = (to_phys(max_w), to_phys(max_h));
                if pw > 0 || ph > 0 {
                    flags |= 1 << 5; // PMaxSize
                    hints.max_w = if pw > 0 { pw } else { i32::MAX };
                    hints.max_h = if ph > 0 { ph } else { i32::MAX };
                }
            }
            if let Some((inc_w, inc_h)) = self.resize_limits.size_increment {
                let (iw, ih) = (to_phys(inc_w), to_phys(inc_h));
                if iw > 0 || ih > 0 {
                    flags |= (1 << 6) | (1 << 8); // PResizeInc | PBaseSize
                    hints.width_inc = iw.max(1);
                    hints.height_inc = ih.max(1);
                    hints.base_width = hints.min_w;
                    hints.base_height = hints.min_h;
                }
            }
            if let Some((aw, ah)) = self.resize_limits.aspect_ratio
                && aw > 0
                && ah > 0
            {
                let (ax, ay) = (
                    aw.min(i32::MAX as u32) as c_int,
                    ah.min(i32::MAX as u32) as c_int,
                );
                flags |= 1 << 7; // PAspect
                hints.min_aspect_x = ax;
                hints.min_aspect_y = ay;
                hints.max_aspect_x = ax;
                hints.max_aspect_y = ay;
            }
            hints.flags = flags;
        }
        unsafe {
            snh(self.dpy, self.win, &mut hints);
            if let Some(xsync) = self.fns.sync {
                xsync(self.dpy, 0);
            } else {
                (self.fns.flush)(self.dpy);
            }
        }
    }

    pub(super) fn center_child(&self) {
        let (Some(qt), Some(mw), Some(ga), Some(xf)) = (
            self.fns.query_tree,
            self.fns.move_win,
            self.fns.get_attrs,
            self.fns.xfree,
        ) else {
            return;
        };
        unsafe {
            let mut root: c_ulong = 0;
            let mut parent: c_ulong = 0;
            let mut children: *mut c_ulong = null_mut();
            let mut count: c_uint = 0;
            if qt(
                self.dpy,
                self.win,
                &mut root,
                &mut parent,
                &mut children,
                &mut count,
            ) == 0
            {
                return;
            }
            let child = if count > 0 && !children.is_null() {
                *children
            } else {
                0
            };
            if !children.is_null() {
                xf(children.cast());
            }
            if child == 0 {
                return;
            }
            let mut outer_a: XWindowAttributes = std::mem::zeroed();
            let mut child_a: XWindowAttributes = std::mem::zeroed();
            if ga(self.dpy, self.win, &mut outer_a) == 0 || ga(self.dpy, child, &mut child_a) == 0 {
                return;
            }
            let x = (outer_a.width - child_a.width).max(0) / 2;
            let y = (outer_a.height - child_a.height).max(0) / 2;
            if child_a.x != x || child_a.y != y {
                mw(self.dpy, child, x, y);
                (self.fns.flush)(self.dpy);
            }
        }
    }

    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        if self.destroyed || self.disconnected {
            return;
        }
        let Some(snh) = self.fns.set_wm_normal_hints else {
            return;
        };
        let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
        let mut supplied: c_long = 0;
        if let Some(gnh) = self.fns.get_wm_normal_hints {
            unsafe {
                let _ = gnh(self.dpy, self.win, &mut hints, &mut supplied);
            }
        }
        match min {
            Some((w, h)) => {
                hints.flags |= 1 << 4; // PMinSize
                hints.min_w = w.max(1).min(i32::MAX as u32) as c_int;
                hints.min_h = h.max(1).min(i32::MAX as u32) as c_int;
            }
            None => {
                hints.flags &= !(1 << 4);
                hints.min_w = 0;
                hints.min_h = 0;
            }
        }
        unsafe {
            snh(self.dpy, self.win, &mut hints);
            if let Some(xsync) = self.fns.sync {
                xsync(self.dpy, 0);
            } else {
                (self.fns.flush)(self.dpy);
            }
        }
    }

    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        (self.cur_w, self.cur_h) = (w.max(1), h.max(1));
    }

    pub(super) fn initial_size(&self) -> (u32, u32) {
        (self.cur_w, self.cur_h)
    }
    pub(super) fn event_fd(&self) -> Option<c_int> {
        let fd = unsafe { (self.fns.connection_number)(self.dpy) };
        (fd >= 0).then_some(fd)
    }
    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (0, self.last_input_time)
    }
    pub(super) fn set_title(&mut self, title: &str) {
        if self.destroyed || self.disconnected {
            return;
        }
        if let Some(cp) = self.fns.change_prop {
            if self.atom_net_wm_name != 0 && self.atom_utf8 != 0 {
                unsafe {
                    cp(
                        self.dpy,
                        self.win,
                        self.atom_net_wm_name,
                        self.atom_utf8,
                        8,
                        0,
                        title.as_ptr(),
                        title.len() as c_int,
                    )
                };
            }
            unsafe {
                cp(
                    self.dpy,
                    self.win,
                    39,
                    XA_STRING,
                    8,
                    0,
                    title.as_ptr(),
                    title.len() as c_int,
                );
                (self.fns.flush)(self.dpy);
            }
        }
    }
    pub(super) fn work_area_for_scale(&self, scale: f64) -> Option<(i32, i32, u32, u32)> {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.scale_factor().max(1.0)
        };
        let mut phys: Option<(i32, i32, u32, u32)> = None;
        if self.atom_workarea != 0
            && self.root_win != 0
            && let (Some(gwp), Some(xf)) = (self.fns.get_win_prop, self.fns.xfree)
        {
            let (mut ty, mut fmt, mut n, mut after, mut prop) = (0, 0, 0, 0, null_mut());
            if unsafe {
                gwp(
                    self.dpy,
                    self.root_win,
                    self.atom_workarea,
                    0,
                    4,
                    0,
                    6,
                    &mut ty,
                    &mut fmt,
                    &mut n,
                    &mut after,
                    &mut prop,
                )
            } == 0
                && !prop.is_null()
            {
                if fmt == 32 && n >= 4 {
                    let vals = unsafe { std::slice::from_raw_parts(prop.cast::<c_ulong>(), 4) };
                    let (x, y, w, h) = (
                        vals[0] as i32,
                        vals[1] as i32,
                        vals[2] as u32,
                        vals[3] as u32,
                    );
                    if w > 0 && h > 0 {
                        phys = Some((x, y, w, h));
                    }
                }
                unsafe { xf(prop.cast()) };
            }
        }
        if phys.is_none()
            && self.root_win != 0
            && let Some(ga) = self.fns.get_attrs
        {
            let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
            if unsafe { ga(self.dpy, self.root_win, &mut attrs) } != 0
                && attrs.width > 0
                && attrs.height > 0
            {
                phys = Some((0, 0, attrs.width as u32, attrs.height as u32));
            }
        }
        phys.map(|(x, y, w, h)| {
            (
                (f64::from(x) / s).round() as i32,
                (f64::from(y) / s).round() as i32,
                (f64::from(w) / s).floor().max(1.0) as u32,
                (f64::from(h) / s).floor().max(1.0) as u32,
            )
        })
    }
    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        if self.destroyed || self.disconnected || self.dpy.is_null() || self.win == 0 {
            None
        } else {
            Some(RawSurfaceHandle::Xlib {
                display: self.dpy as usize,
                window: self.win,
            })
        }
    }
    fn clipboard_atoms(&self) -> X11ClipboardAtoms {
        X11ClipboardAtoms {
            utf8_string: self.atom_utf8,
            string: XA_STRING,
            text_plain_utf8: self.atom_text_plain_utf8,
            incr: self.atom_incr,
        }
    }
    fn clipboard_image_atoms(&self) -> X11ClipboardImageAtoms {
        X11ClipboardImageAtoms {
            image_png: self.atom_image_png as u32,
            targets: self.atom_targets as u32,
            atom: if self.atom_atom != 0 {
                self.atom_atom as u32
            } else {
                4
            },
            incr: self.atom_incr as u32,
        }
    }
    pub(super) fn scale_factor(&self) -> f64 {
        self.scale_state.effective()
    }
    pub(super) fn set_scale(&mut self, scale: f64) {
        let _ = self.scale_state.set_manual_scale(scale);
    }
    pub(super) fn set_host_scale_override(&mut self, scale: Option<f64>) {
        let _ = self.scale_state.set_host_override(scale);
    }
    pub(super) fn refresh_hz(&self) -> f64 {
        self.refresh_hz
    }
    pub(super) fn wake_fd(&self) -> Arc<WakeFd> {
        Arc::clone(&self.wake)
    }
    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        if self.destroyed || self.disconnected {
            return;
        }
        let Some(rect) = rect else {
            self.reset_xic_preedit();
            return;
        };
        if self.xic.is_null() {
            return;
        }
        let (Some(set_ic), Some(va), Some(xf)) = (
            self.fns.set_ic_values,
            self.fns.va_create_nested_list,
            self.fns.xfree,
        ) else {
            return;
        };
        let s = self.scale_factor();
        let spot = XPoint {
            x: (f64::from(rect.x) * s)
                .round()
                .clamp(f64::from(c_short::MIN), f64::from(c_short::MAX)) as c_short,
            y: (f64::from(rect.bottom()) * s)
                .round()
                .clamp(f64::from(c_short::MIN), f64::from(c_short::MAX)) as c_short,
        };
        unsafe {
            let preedit_attr = va(
                0,
                c"spotLocation".as_ptr(),
                &spot as *const XPoint,
                null::<c_void>(),
            );
            if !preedit_attr.is_null() {
                let _ = set_ic(
                    self.xic,
                    c"preeditAttributes".as_ptr(),
                    preedit_attr,
                    null::<c_void>(),
                );
                xf(preedit_attr);
            }
            (self.fns.flush)(self.dpy);
        }
    }

    fn read_root_scale(&self) -> f64 {
        let intern = |name: &[u8]| self.intern(name);
        discover_x11_dpi(
            self.dpy,
            self.screen,
            self.root_win,
            self.atom_rm,
            self.xcb.as_ref(),
            &intern,
            self.fns.rm_string,
        )
    }

    fn apply_os_scale_change(&mut self) {
        let new_scale = self.read_root_scale();
        if let Some(changed) = self.scale_state.on_os_scale(new_scale, 1e-4) {
            self.queued.push(NativeEvent::ScaleChanged(changed));
            if self.standalone {
                self.apply_standalone_size_hints();
            }
        }
    }

    fn subscribe_xsettings_owner(&mut self, hint_owner: Option<u32>) {
        if self.atom_xsettings_sel == 0 {
            return;
        }
        let Some(xcb) = self.xcb.as_ref() else {
            return;
        };
        let owner = hint_owner
            .filter(|&w| w != 0)
            .or_else(|| xcb.get_selection_owner(self.atom_xsettings_sel as u32));
        self.xsettings_owner = 0;
        if let Some(owner) = owner {
            let owner_ul = c_ulong::from(owner);
            if owner_ul != 0
                && owner_ul != self.win
                && owner_ul != self.root_win
                && xcb.select_input_checked(owner, 0x0042_0000)
            {
                self.xsettings_owner = owner_ul;
            }
        }
    }

    fn serve_selection_request(&self, req: &XSelectionRequestEvent) {
        let Some(xcb) = self.xcb.as_ref() else {
            return;
        };
        let prop = if req.property != 0 {
            req.property
        } else {
            req.target
        };
        let mut notify_prop = 0u32;
        self.flush();
        if req.selection == self.atom_clipboard && self.atom_clipboard != 0 {
            if req.target == self.atom_targets && self.atom_targets != 0 {
                let targets = [self.atom_targets as u32, self.atom_utf8 as u32, 31u32];
                let atom_ty = if self.atom_atom != 0 {
                    self.atom_atom as u32
                } else {
                    4
                };
                if xcb.replace_property_u32_checked(
                    req.requestor as u32,
                    prop as u32,
                    atom_ty,
                    &targets,
                ) {
                    notify_prop = prop as u32;
                }
            } else if (req.target == self.atom_utf8 || req.target == 31)
                && let Some(ref text) = self.clipboard
                && xcb.replace_property_bytes_checked(
                    req.requestor as u32,
                    prop as u32,
                    req.target as u32,
                    text.as_bytes(),
                )
            {
                notify_prop = prop as u32;
            }
        }
        let wire = encode_xcb_selection_notify(
            req.time as u32,
            req.requestor as u32,
            req.selection as u32,
            req.target as u32,
            notify_prop,
        );
        let _ = xcb.send_event_checked(false, req.requestor as u32, 0, &wire);
    }

    pub(super) fn clipboard_read(&self) -> super::ClipboardRead {
        if self.destroyed || self.disconnected {
            return self
                .clipboard
                .clone()
                .map_or(super::ClipboardRead::Failed, |t| {
                    super::ClipboardRead::Ready(Some(t))
                });
        }
        if self.atom_clipboard == 0 {
            return super::ClipboardRead::Ready(self.clipboard.clone());
        }
        if let Some(owner) = self.fns.get_sel_owner {
            // SAFETY: the display is live and used on its owning thread.
            match unsafe { owner(self.dpy, self.atom_clipboard) } {
                0 => return super::ClipboardRead::Ready(None),
                id if id == self.win => return super::ClipboardRead::Ready(self.clipboard.clone()),
                _ => {}
            }
        }
        let (selection, prop, atoms) = (
            self.atom_clipboard as u32,
            self.atom_prop as u32,
            self.clipboard_atoms(),
        );
        super::ClipboardRead::Remote(Box::new(move || read_selection(selection, prop, atoms)))
    }

    pub(super) fn clipboard_image_read(&self, max_bytes: usize) -> super::ClipboardImageRead {
        use morf_core::ClipboardImageOutcome;
        if self.destroyed || self.disconnected {
            return super::ClipboardImageRead::Ready(ClipboardImageOutcome::Failed(
                "X11 display disconnected".into(),
            ));
        }
        if self.atom_clipboard == 0 || self.atom_image_png == 0 || self.atom_targets == 0 {
            return super::ClipboardImageRead::Ready(ClipboardImageOutcome::Unsupported);
        }
        if let Some(owner) = self.fns.get_sel_owner {
            // SAFETY: the display is live and used on its owning thread.
            match unsafe { owner(self.dpy, self.atom_clipboard) } {
                0 => return super::ClipboardImageRead::Ready(ClipboardImageOutcome::Empty),
                id if id == self.win => {
                    return super::ClipboardImageRead::Ready(ClipboardImageOutcome::Unsupported);
                }
                _ => {}
            }
        }
        let (selection, prop, atoms) = (
            self.atom_clipboard as u32,
            self.atom_prop as u32,
            self.clipboard_image_atoms(),
        );
        super::ClipboardImageRead::Remote(Box::new(move |cancel| {
            read_selection_image(selection, prop, atoms, max_bytes, &cancel)
        }))
    }

    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        self.clipboard = Some(text.to_owned());
        if self.destroyed || self.disconnected {
            return false;
        }
        if self.atom_clipboard != 0
            && let Some(sso) = self.fns.set_sel_owner
        {
            unsafe {
                sso(self.dpy, self.atom_clipboard, self.win, 0);
                (self.fns.flush)(self.dpy);
            }
        }
        true
    }
    pub(super) fn forward_key_to_parent(
        &mut self,
        key: NativeKey,
        mods: NativeMods,
        pressed: bool,
    ) {
        if self.destroyed || self.disconnected || self.parent == 0 {
            return;
        }
        let (Some(xcb), Some(k2c)) = (self.xcb.as_ref(), self.fns.keysym_to_keycode) else {
            return;
        };
        let kc = unsafe { k2c(self.dpy, x11_key_to_keysym(key)) };
        if kc == 0 {
            return;
        }
        let state = (if mods.shift { 1u16 } else { 0 })
            | (if mods.ctrl { 4 } else { 0 })
            | (if mods.alt { 8 } else { 0 })
            | (if mods.meta { 64 } else { 0 });
        let wire = encode_xcb_key_event(
            pressed,
            kc,
            0,
            self.root_win as u32,
            self.parent as u32,
            0,
            0,
            0,
            0,
            0,
            state,
            true,
        );
        self.flush();
        let _ = xcb.send_event_checked(
            false,
            self.parent as u32,
            if pressed { 1 } else { 2 },
            &wire,
        );
    }
    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        self.keys
            .set(claims, self.parent != 0 && self.parent != self.root_win);
    }
    fn forward_raw_key(&mut self, ev: &XEventBuf) {
        let Some(xcb) = self.xcb.as_ref() else {
            return;
        };
        if self.parent == 0 {
            return;
        }
        let key = *ev.key();
        let pressed = key.ev_type == 2;
        let mask = if pressed { 1u32 } else { 2u32 };
        let wire = encode_xcb_key_event(
            pressed,
            key.keycode as u8,
            key.time as u32,
            key.root as u32,
            self.parent as u32,
            0,
            key.x_root as i16,
            key.y_root as i16,
            key.x as i16,
            key.y as i16,
            key.state as u16,
            key.same_screen != 0,
        );
        self.flush();
        let _ = xcb.send_event_checked(true, self.parent as u32, mask, &wire);
    }
    fn set_input_focus_window(&self, target: c_ulong, timestamp: u32) {
        const REVERT_TO_PARENT: u8 = 2;
        if let Some(xcb) = self.xcb.as_ref() {
            // SAFETY: `self.dpy` is a live X11 display handle; flush pending Xlib requests before XCB.
            self.flush();
            let _ = xcb.set_input_focus_checked(REVERT_TO_PARENT, target as u32, timestamp);
            return;
        }
        // Fallback when `libX11-xcb.so.1` is unavailable: only permitted on standalone top-level
        // windows (`self.parent == 0`) where we own the process — never swap the process-global
        // Xlib error handler inside an embedded host process where other UI toolkits run threads.
        // Require `XSync` so all async errors are drained before restoring `prev`.
        if self.parent != 0 {
            return;
        }
        let (Some(f), Some(seh), Some(xsync)) = (
            self.fns.set_input_focus,
            self.fns.set_error_handler,
            self.fns.sync,
        ) else {
            return;
        };
        let _guard = X11_FALLBACK_ERR_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by `X11_FALLBACK_ERR_LOCK`; `prev` is restored after `XSync`.
        let prev = unsafe { seh(Some(x11_ignore_error)) };
        // SAFETY: `self.dpy` is live; `XSync` drains any `BadMatch`/`BadWindow` before restore.
        unsafe {
            f(
                self.dpy,
                target,
                c_int::from(REVERT_TO_PARENT),
                c_ulong::from(timestamp),
            );
            xsync(self.dpy, 0);
            seh(prev);
        }
    }
    fn select_input_checked(&self, target: c_ulong, mask: c_long) {
        if target == 0 || self.destroyed || self.disconnected {
            return;
        }
        if let Some(xcb) = self.xcb.as_ref() {
            // SAFETY: `self.dpy` is a live X11 display handle; flush pending Xlib requests before XCB.
            self.flush();
            let _ = xcb.select_input_checked(target as u32, mask as u32);
        }
        // Never fall back to `XSetErrorHandler` + `XSelectInput`: this helper targets embedded
        // host parent windows where mutating the process-global Xlib error handler is forbidden.
    }

    fn send_xembed_request_focus(&self) {
        if self.parent == 0 || self.atom_xembed == 0 || self.destroyed || self.disconnected {
            return;
        }
        let wire = encode_xembed_request_focus(
            self.parent as u32,
            self.atom_xembed as u32,
            self.last_input_time,
        );
        if let Some(xcb) = self.xcb.as_ref() {
            self.flush();
            let _ = xcb.send_event_checked(false, self.parent as u32, 0, &wire);
        } else if let Some(se) = self.fns.send_event {
            let mut cm = XClientMessageEvent {
                ev_type: 33,
                serial: 0,
                send_event: 1,
                display: self.dpy,
                window: self.parent,
                message_type: self.atom_xembed,
                format: 32,
                data: [
                    self.last_input_time as c_long,
                    XEMBED_REQUEST_FOCUS,
                    0,
                    0,
                    0,
                ],
            };
            unsafe {
                se(
                    self.dpy,
                    self.parent,
                    0,
                    0,
                    (&mut cm as *mut XClientMessageEvent).cast(),
                );
                (self.fns.flush)(self.dpy);
            }
        }
    }

    fn has_active_preedit(&self) -> bool {
        // SAFETY: `self.ime_state` is owned by `self` and accessed on the UI thread.
        !self.ime_state.is_null() && unsafe { !(&*self.ime_state).preedit.is_empty() }
    }

    fn reset_xic_preedit(&mut self) {
        if !self.xic.is_null()
            && let Some(reset_fn) = self.fns.reset_ic
        {
            // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`; any non-null buffer
            // returned by `Xutf8ResetIC` / `XmbResetIC` is Xlib-allocated and freed via `XFree`.
            let buf = unsafe { reset_fn(self.xic) };
            if !buf.is_null()
                && let Some(xf) = self.fns.xfree
            {
                unsafe { xf(buf.cast()) };
            }
        }
        if !self.ime_state.is_null() {
            // SAFETY: `self.ime_state` is owned by `self` and accessed on the UI thread.
            unsafe { &mut *self.ime_state }.clear();
            self.flush_ime_state_into_queued();
        }
    }

    fn focus_gained(&mut self) {
        if !self.xic.is_null()
            && let Some(f) = self.fns.set_ic_focus
        {
            // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`.
            unsafe { f(self.xic) };
        }
        self.queued.push(NativeEvent::FocusChanged(true));
    }

    fn focus_lost(&mut self) {
        // X11 FocusOut MUST NEVER cancel held pointer buttons (X11 mid-click invariant).
        self.reset_input(ResetReason::FocusLost);
        if !self.xic.is_null()
            && let Some(f) = self.fns.unset_ic_focus
        {
            // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`.
            unsafe { f(self.xic) };
        }
        self.queued.push(NativeEvent::FocusChanged(false));
    }

    fn reset_input(&mut self, reason: ResetReason) {
        if self.keys.reset_for(reason) {
            self.pending_repeat_key = None;
            self.mod_tracker.clear();
            if !self.ime_state.is_null() {
                // SAFETY: `self.ime_state` is owned by `self` and accessed on the UI thread.
                unsafe { &mut *self.ime_state }.clear();
                self.flush_ime_state_into_queued();
            }
        }
        let _ = apply_pointer_reset(reason, &mut self.buttons_down, false, &mut self.queued);
    }

    pub(super) fn observed_focus(&self) -> Option<bool> {
        if self.destroyed || self.disconnected {
            return None;
        }
        let (mut window, mut revert) = (0, 0);
        // SAFETY: the display is live and both output pointers are valid for the call.
        let ok = unsafe { (self.fns.get_input_focus?)(self.dpy, &mut window, &mut revert) };
        (ok != 0).then_some(window == self.win)
    }

    pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
        if self.destroyed || self.disconnected {
            return;
        }
        if !focused {
            self.reset_input(ResetReason::FocusLost);
        } else if self.parent != 0 {
            self.send_xembed_request_focus();
        }
        let target = if focused {
            self.win
        } else if self.parent != 0 {
            self.parent
        } else {
            return;
        };
        self.set_input_focus_window(target, 0);
    }
    pub(super) fn start_outbound_drag(
        &mut self,
        ticket: matari_audio_drag_and_drop::StartTicket,
        origin: matari_audio_drag_and_drop::DragOrigin<'_>,
    ) -> Result<(), super::dnd_outbound::OutboundStartErr> {
        use super::dnd_outbound::OutboundStartErr;
        if self.destroyed || self.disconnected {
            return Err(OutboundStartErr::Rejected(ticket.reject(
                std::io::Error::other("X11 window is destroyed or disconnected"),
            )));
        }
        let Some(press) = self.last_press else {
            return Err(OutboundStartErr::Rejected(ticket.reject(
                std::io::Error::other(
                    "X11 outbound drag requires an initiating pointer button press",
                ),
            )));
        };
        if self.x11rb_conn.is_none() {
            match x11rb::rust_connection::RustConnection::connect(None) {
                Ok((conn, _)) => self.x11rb_conn = Some(Box::new(conn)),
                Err(err) => {
                    return Err(OutboundStartErr::Rejected(ticket.reject(
                        std::io::Error::other(format!("x11rb connect failed: {err}")),
                    )));
                }
            }
        }
        let conn = self.x11rb_conn.as_deref().expect("connected");
        if let Some(old) = self.outbound_drag.take() {
            let _ = old.supersede(conn);
        }
        if let Some(ungrab) = self.fns.ungrab_pointer {
            unsafe { ungrab(self.dpy, c_ulong::from(press.time)) };
        }
        if let Some(sync) = self.fns.sync {
            unsafe { sync(self.dpy, 0) };
        } else {
            self.flush();
        }
        match ticket.start_x11(conn, origin, press) {
            Ok(session) => {
                self.outbound_drag = Some(session);
                self.outbound_drag_lmb_released = false;
                Ok(())
            }
            Err(err) => Err(OutboundStartErr::Failed(err.to_string())),
        }
    }
    fn pump_outbound_drag(&mut self) {
        use x11rb::connection::Connection;
        let (Some(session), Some(conn)) = (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref())
        else {
            return;
        };
        let mut finished = false;
        loop {
            match conn.poll_for_event() {
                Ok(Some(ev)) => {
                    if let Some((x, y, state)) = super::dnd_outbound::x11_lmb_release_event(&ev) {
                        self.outbound_drag_lmb_released = true;
                        self.last_pos = (x, y);
                        self.buttons_down.remove(NativeButton::Primary);
                        self.queued.push(NativeEvent::PointerUp(
                            NativeButton::Primary,
                            x,
                            y,
                            x11_mods(state),
                        ));
                    }
                    match session.handle_event(conn, &ev) {
                        Ok(matari_audio_drag_and_drop::X11SessionStatus::Active) => {}
                        Ok(matari_audio_drag_and_drop::X11SessionStatus::Finished) | Err(_) => {
                            finished = true;
                            break;
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            match session.poll(conn) {
                Ok(matari_audio_drag_and_drop::X11SessionStatus::Active) => {}
                Ok(matari_audio_drag_and_drop::X11SessionStatus::Finished) | Err(_) => {
                    finished = true;
                }
            }
        }
        if finished {
            self.finish_outbound_drag();
        }
    }

    fn finish_outbound_drag(&mut self) {
        if !self.outbound_drag_lmb_released {
            // When a Hyprland Wayland drag finishes outside XWayland, X11 never delivers
            // `ButtonRelease`; emit a synthetic primary release at the last pointer position
            // so MORF's button/drag state never stays latched down after the drag completes.
            self.buttons_down.remove(NativeButton::Primary);
            self.queued.push(NativeEvent::PointerUp(
                NativeButton::Primary,
                self.last_pos.0,
                self.last_pos.1,
                NativeMods::default(),
            ));
        }
        self.outbound_drag = None;
        self.outbound_drag_lmb_released = false;
        self.wake.wake();
    }
    fn resize_timeout(&self, now: std::time::Instant) -> Option<u32> {
        let transfer = self.pending_drop.as_ref().map(|d| {
            d.deadline
                .saturating_duration_since(now)
                .as_nanos()
                .div_ceil(1_000_000) as u32
        });
        super::PumpDeadline::wait_ms(transfer, self.parent_resize_timeout(now))
    }

    fn parent_resize_timeout(&self, now: std::time::Instant) -> Option<u32> {
        let deferred = self.deferred_parent_resize?;
        if self.pending_host_resize {
            return None;
        }
        let latest = self
            .recent_host_sizes
            .iter()
            .filter(|(size, _)| *size == deferred)
            .map(|(_, ts)| *ts)
            .max();
        Some(resize_echo_remaining(
            now,
            self.host_target_size.map(|(_, t)| t),
            latest,
        ))
    }

    pub(super) fn has_pending_events(&mut self) -> bool {
        if self.close_pending
            || !self.queued.is_empty()
            || self.pending_dock_resize.is_some()
            || (!self.ime_state.is_null() && !unsafe { &*self.ime_state }.events.is_empty())
        {
            return true;
        }
        if self.destroyed || self.disconnected {
            return false;
        }
        // Flush outbound requests first so `XPending` cannot miss replies or leave requests
        // stalled in Xlib's output buffer before `poll()`, then check Xlib's userspace queue.
        // SAFETY: `self.dpy` is live while `!self.destroyed && !self.disconnected`.
        unsafe {
            (self.fns.flush)(self.dpy);
            (self.fns.pending)(self.dpy) > 0
        }
    }

    pub(super) fn wait_many_timeout_detailed(
        &mut self,
        extra_fds: &[c_int],
        timeout_ms: Option<u32>,
    ) -> super::WaitWake {
        if self.has_pending_events() {
            return super::WaitWake::Primary;
        }
        if self.destroyed || self.disconnected {
            return super::WaitWake::Timeout;
        }
        let timeout_ms = super::PumpDeadline::wait_ms(
            timeout_ms,
            self.resize_timeout(std::time::Instant::now()),
        );
        let drag_fd = self
            .x11rb_conn
            .as_ref()
            .filter(|_| self.outbound_drag.is_some())
            .map(|conn| conn.stream().as_raw_fd());
        let timeout = super::PumpDeadline::wait_ms(timeout_ms, drag_fd.map(|_| 16));
        let (wake, primary_disc) = poll_many_fds_detailed_with_disc(
            self.event_fd(),
            extra_fds,
            drag_fd,
            &self.wake,
            timeout,
        );
        if primary_disc {
            self.disconnected = true;
            self.close_pending = true;
            return super::WaitWake::Primary;
        }
        if !wake.woke()
            && (self.resize_timeout(std::time::Instant::now()) == Some(0)
                || (drag_fd.is_some() && timeout_ms != Some(0)))
        {
            return super::WaitWake::Primary;
        }
        wake
    }

    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        self.wait_many_timeout_detailed(&[], timeout_ms).woke()
    }

    fn send_xdnd_msg(&self, target: c_ulong, msg_type: c_ulong, data: [c_long; 5]) {
        if target == 0 || msg_type == 0 {
            return;
        }
        let Some(xcb) = self.xcb.as_ref() else {
            return;
        };
        let wire =
            encode_xcb_client_message_32(target as u32, msg_type as u32, data.map(|w| w as u32));
        self.flush();
        let _ = xcb.send_event_checked(false, target as u32, 0, &wire);
    }
    fn uninstall_xdnd_proxy(&mut self) {
        if self.xdnd_proxy_owner != 0 {
            let top = self.xdnd_proxy_owner as u32;
            let proxy = self.xdnd_proxy_atom as u32;
            let aware = self.xdnd.aware as u32;
            let target = self.xdnd_proxy_win as u32;
            let clear_aware = self.xdnd_proxy_set_aware;
            // Only remove XdndProxy / XdndAware from `top` if our proxy window is still installed;
            // never clobber a proxy subsequently replaced by the host or another plugin.
            if let Some(xcb) = self.xcb.as_ref() {
                let still_ours = proxy != 0
                    && target != 0
                    && xcb
                        .get_property_u32_vec(top, proxy, 33, 1)
                        .is_some_and(|vals| vals.first().copied() == Some(target));
                if still_ours {
                    self.flush();
                    if proxy != 0 {
                        let _ = xcb.delete_property_checked(top, proxy);
                    }
                    if clear_aware && aware != 0 {
                        let _ = xcb.delete_property_checked(top, aware);
                    }
                }
            }
            self.xdnd_proxy_owner = 0;
            self.xdnd_proxy_set_aware = false;
        }
    }

    fn install_xdnd_proxy(&mut self) {
        let aware = self.xdnd.aware;
        let proxy = self.xdnd_proxy_atom;
        let target = self.xdnd_proxy_win;
        if aware == 0 || proxy == 0 || target == 0 || self.xcb.is_none() {
            return;
        }
        let top = self.top_level_ancestor();
        if top == 0 || top == self.win || top == target || top == self.root_win {
            return;
        }
        if top == self.xdnd_proxy_owner {
            return;
        }
        if self.xdnd_proxy_owner != 0 {
            self.uninstall_xdnd_proxy();
        }
        let Some(xcb) = self.xcb.as_ref() else {
            return;
        };
        // Never hijack a top-level host window that already declares `XdndProxy` or `XdndAware`
        // (e.g. a DAW main window with its own drop targets; X11 sources still walk to `self.win`
        // directly since `self.win` carries `XdndAware=5`). Only attach our proxy to wrapper
        // toplevels that have neither property (such as XWayland floating plugin popups).
        if xcb.has_property(top as u32, proxy as u32) || xcb.has_property(top as u32, aware as u32)
        {
            return;
        }
        let win_ty: u32 = 33; // XA_WINDOW
        let atom_ty: u32 = if self.atom_atom != 0 {
            self.atom_atom as u32
        } else {
            4
        };
        let target_u32 = target as u32;
        let top_u32 = top as u32;
        let proxy_u32 = proxy as u32;
        let aware_u32 = aware as u32;
        self.flush();
        // Per XDND v5 proxy spec, both the top-level wrapper and dedicated proxy window
        // carry `XdndProxy = target` (`xdnd_proxy_win`), keeping direct `self.win` drops
        // distinguishable from toplevel-proxied XWayland/compositor drops.
        let target_ok =
            xcb.replace_property_u32_checked(target_u32, proxy_u32, win_ty, &[target_u32]);
        let top_proxy_ok = target_ok
            && xcb.replace_property_u32_checked(top_u32, proxy_u32, win_ty, &[target_u32]);
        let top_aware_ok =
            top_proxy_ok && xcb.replace_property_u32_checked(top_u32, aware_u32, atom_ty, &[5]);
        if top_aware_ok {
            self.xdnd_proxy_owner = top;
            self.xdnd_proxy_set_aware = true;
        } else if top_proxy_ok {
            let _ = xcb.delete_property_checked(top_u32, proxy_u32);
        }
    }

    fn xdnd_pick_file_offer_from_src(
        &self,
        src: c_ulong,
        inline: Option<&[c_long]>,
        has_type_list: bool,
    ) -> c_ulong {
        let candidates = [
            self.xdnd.uri_list,
            self.xdnd_extra_uris[0],
            self.xdnd_extra_uris[1],
            self.xdnd_extra_uris[2],
            self.xdnd_extra_uris[3],
        ];
        if let Some(inline_types) = inline {
            for &cand in &candidates {
                if cand != 0 && inline_types.contains(&(cand as c_long)) {
                    return cand;
                }
            }
        }
        if !has_type_list || src == 0 {
            return 0;
        }
        let Some(xcb) = self.xcb.as_ref() else {
            return 0;
        };
        let type_list = self.intern(b"XdndTypeList\0");
        if type_list == 0 {
            return 0;
        }
        self.flush();
        let Some(list) = xcb.get_property_u32_vec(src as u32, type_list as u32, 4, 256) else {
            return 0;
        };
        for &cand in &candidates {
            if cand != 0 && list.contains(&(cand as u32)) {
                return cand;
            }
        }
        0
    }

    fn request_uris(&self, time: c_ulong) -> bool {
        let Some(convert) = self.fns.convert_sel else {
            return false;
        };
        if self.xdnd.selection == 0 || self.xdnd_offer_atom == 0 || self.atom_prop == 0 {
            return false;
        }
        // SAFETY: all Xlib calls stay on the display thread. SelectionNotify
        // arrives through the normal pump, including rejection (property None).
        unsafe {
            convert(
                self.dpy,
                self.xdnd.selection,
                self.xdnd_offer_atom,
                self.atom_prop,
                self.win,
                time,
            );
        }
        self.flush();
        true
    }

    fn selection_notify(&mut self, e: &XSelectionEvent) {
        if e.requestor != self.win
            || e.selection != self.xdnd.selection
            || e.target != self.xdnd_offer_atom
        {
            return;
        }
        let mut paths = Vec::new();
        if e.property == self.atom_prop
            && e.property != 0
            && let (Some(get), Some(free)) = (self.fns.get_win_prop, self.fns.xfree)
        {
            let (mut ty, mut fmt, mut n, mut after, mut ptr) = (0, 0, 0, 0, null_mut());
            // SAFETY: Xlib fills the outputs and allocates the returned property.
            let rc = unsafe {
                get(
                    self.dpy, self.win, e.property, 0, 65536, 1, 0, &mut ty, &mut fmt, &mut n,
                    &mut after, &mut ptr,
                )
            };
            if !ptr.is_null() {
                if rc == 0 && fmt == 8 && after == 0 && n <= 262144 {
                    // SAFETY: format 8 gives exactly n bytes before XFree.
                    let raw = unsafe { std::slice::from_raw_parts(ptr, n as usize) };
                    paths = crate::dnd::parse_uri_list(raw);
                    if paths.is_empty()
                        && let Ok(text) = std::str::from_utf8(raw)
                    {
                        paths.extend(
                            text.lines()
                                .map(str::trim)
                                .filter(|s| s.starts_with('/') && !s.contains('\0'))
                                .map(str::to_owned),
                        );
                    }
                }
                // SAFETY: release this XGetWindowProperty allocation once.
                unsafe {
                    free(ptr.cast());
                }
            }
        }
        if let Some(mut drop) = self.pending_drop.take() {
            if e.property == 0
                && drop.retries > 0
                && std::time::Instant::now() < drop.deadline
                && self.request_uris(0)
            {
                drop.retries -= 1;
                self.pending_drop = Some(drop);
            } else {
                self.finish_drop(drop, paths);
            }
        } else if self.xdnd_src != 0 && !paths.is_empty() {
            self.xdnd_cached_paths = paths;
            if self.xdnd_entered {
                self.enter_files();
                if let Some((x, y)) = self.xdnd_hover {
                    self.queued
                        .push_file_drop(crate::dnd::InboundDropEvent::Hover { x, y });
                }
            }
        }
    }

    fn enter_files(&mut self) {
        self.xdnd_entered = true;
        self.queued
            .push_file_drop(crate::dnd::InboundDropEvent::Enter(
                crate::dnd::DropData::Files(self.xdnd_cached_paths.clone()),
            ));
    }

    fn finish_drop(&mut self, drop: PendingDrop, paths: Vec<String>) {
        use crate::dnd::{DropData, InboundDropEvent};
        let accepted = !paths.is_empty();
        self.send_xdnd_msg(
            drop.source,
            self.xdnd.finished,
            [
                drop.reply as c_long,
                c_long::from(accepted),
                if accepted {
                    self.xdnd.copy as c_long
                } else {
                    0
                },
                0,
                0,
            ],
        );
        (self.xdnd_src, self.xdnd_offer_atom, self.xdnd_entered) = (0, 0, false);
        self.queued.push(NativeEvent::FileDrop(if accepted {
            InboundDropEvent::Drop(DropData::Files(paths))
        } else {
            InboundDropEvent::Leave
        }));
    }

    fn handle_xdnd(&mut self, cm: &XClientMessageEvent) -> bool {
        let XdndAtoms {
            enter,
            pos,
            leave,
            drop_ev,
            status,
            finished,
            copy,
            ..
        } = self.xdnd;
        let via_proxy = self.xdnd_proxy_win != 0 && cm.window == self.xdnd_proxy_win;
        let reply_win = if via_proxy && self.xdnd_proxy_owner != 0 {
            self.xdnd_proxy_owner
        } else {
            self.win
        };
        // Once LMB has been released on an outbound drag, any newly arriving `XdndEnter`
        // is a fresh inbound drag (even if the compositor never sent `dnd_finished` for our
        // previous outbound drag). Retire the stale outbound session immediately so it never
        // blocks subsequent inbound drops as a false self-drag.
        if cm.message_type == enter
            && enter != 0
            && self.outbound_drag.is_some()
            && self.outbound_drag_lmb_released
        {
            if let (Some(session), Some(conn)) =
                (self.outbound_drag.take(), self.x11rb_conn.as_deref())
            {
                let _ = session.supersede(conn);
            }
            self.outbound_drag_lmb_released = false;
        }
        if (cm.message_type == enter || cm.message_type == leave || cm.message_type == drop_ev)
            && let Some(drop) = self.pending_drop.take()
        {
            self.finish_drop(drop, Vec::new());
        }
        let is_self_drag = |src: c_ulong| {
            self.outbound_drag.is_some()
                || src == self.win
                || (self.xdnd_proxy_win != 0 && src == self.xdnd_proxy_win)
        };
        if cm.message_type == enter && enter != 0 {
            let src = cm.data[0] as c_ulong;
            if is_self_drag(src) {
                return true;
            }
            if self.xdnd_entered {
                self.xdnd_entered = false;
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave));
            }
            self.xdnd_src = src;
            self.xdnd_cached_paths.clear();
            self.xdnd_peeked = false;
            self.xdnd_hover = None;
            self.xdnd_offer_atom =
                self.xdnd_pick_file_offer_from_src(src, Some(&cm.data[2..]), cm.data[1] & 1 != 0);
            // Direct drops targeting `self.win` are already inside our bounds: peek the URI list
            // once while the compositor's drag offer is still active (Hyprland's XWM overwrites
            // `m_dndDataOffers[0]` with the Wayland clipboard when `dropDrag` triggers
            // `onKeyboardFocus -> sendSelectionToDevice`). Proxied drops on `top` defer peeking
            // and `Enter` until `XdndPosition` confirms the pointer is inside `self.win`.
            if !via_proxy && self.xdnd_offer_atom != 0 {
                self.xdnd_peeked = true;
                self.request_uris(0);
                self.enter_files();
            }
            return true;
        }
        if cm.message_type == pos && pos != 0 {
            let src = cm.data[0] as c_ulong;
            if is_self_drag(src) {
                // Always reply `XdndStatus` (reject) per XDND v5 so XWayland's XWM bridge
                // never stalls waiting for a reply during our own outbound drag.
                self.send_xdnd_msg(src, status, [reply_win as c_long, 0, 0, 0, 0]);
                return true;
            }
            if self.xdnd_src != src {
                if self.xdnd_entered {
                    self.xdnd_entered = false;
                    self.queued
                        .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave));
                }
                self.xdnd_src = src;
                self.xdnd_cached_paths.clear();
                self.xdnd_peeked = false;
                self.xdnd_hover = None;
                self.xdnd_offer_atom = self.xdnd_pick_file_offer_from_src(src, None, true);
            }
            let (rx, ry) = (
                c_int::from((cm.data[2] >> 16) as i16),
                c_int::from(cm.data[2] as i16),
            );
            let (mut wx, mut wy, mut child) = (rx, ry, 0 as c_ulong);
            if let Some(tc) = self.fns.translate_coords {
                unsafe {
                    tc(
                        self.dpy,
                        self.root_win,
                        self.win,
                        rx,
                        ry,
                        &mut wx,
                        &mut wy,
                        &mut child,
                    )
                };
            }
            let inside = !via_proxy
                || (wx >= 0
                    && wy >= 0
                    && (wx as u32) < self.cur_w.max(1)
                    && (wy as u32) < self.cur_h.max(1));
            let accepted = self.xdnd_offer_atom != 0 && inside;
            self.xdnd_hover = accepted.then_some((wx as f32, wy as f32));
            if accepted && !self.xdnd_peeked && self.xdnd_cached_paths.is_empty() {
                self.xdnd_peeked = true;
                self.request_uris(cm.data[3] as c_ulong);
            }
            if accepted && !self.xdnd_entered {
                self.enter_files();
            } else if !accepted && self.xdnd_entered {
                self.xdnd_entered = false;
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave));
            }
            let (acc, act) = if accepted {
                (3, copy as c_long)
            } else if via_proxy && self.xdnd_offer_atom != 0 {
                // Reject outside `self.win`, but keep bit 1 (`want_position`) set so the source
                // keeps streaming `XdndPosition` as the pointer moves across `top` toward us.
                (2, 0)
            } else {
                (0, 0)
            };
            self.send_xdnd_msg(self.xdnd_src, status, [reply_win as c_long, acc, 0, 0, act]);
            if let Some((x, y)) = self.xdnd_hover {
                self.queued
                    .push_file_drop(crate::dnd::InboundDropEvent::Hover { x, y });
            }
            return true;
        }
        if cm.message_type == leave && leave != 0 {
            (self.xdnd_src, self.xdnd_offer_atom) = (0, 0);
            self.xdnd_cached_paths.clear();
            self.xdnd_peeked = false;
            self.xdnd_hover = None;
            if self.xdnd_entered {
                self.xdnd_entered = false;
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave));
            }
            return true;
        }
        if cm.message_type == drop_ev && drop_ev != 0 {
            let src = if cm.data[0] != 0 {
                cm.data[0] as c_ulong
            } else {
                self.xdnd_src
            };
            if is_self_drag(src) {
                self.send_xdnd_msg(src, finished, [reply_win as c_long, 0, 0, 0, 0]);
                return true;
            }
            if via_proxy && !self.xdnd_entered {
                self.send_xdnd_msg(src, finished, [reply_win as c_long, 0, 0, 0, 0]);
                (self.xdnd_src, self.xdnd_offer_atom) = (0, 0);
                self.xdnd_cached_paths.clear();
                self.xdnd_peeked = false;
                self.xdnd_hover = None;
                return true;
            }
            let offer = if self.xdnd_offer_atom != 0 {
                self.xdnd_offer_atom
            } else {
                self.xdnd_pick_file_offer_from_src(src, None, true)
            };
            let cached = if src == self.xdnd_src {
                std::mem::take(&mut self.xdnd_cached_paths)
            } else {
                self.xdnd_cached_paths.clear();
                Vec::new()
            };
            self.xdnd_peeked = false;
            self.xdnd_hover = None;
            let drop = PendingDrop {
                source: src,
                reply: reply_win,
                deadline: std::time::Instant::now() + std::time::Duration::from_millis(400),
                retries: 3,
            };
            self.xdnd_offer_atom = offer;
            if cached.is_empty() && self.request_uris(cm.data[2] as c_ulong) {
                self.pending_drop = Some(drop);
            } else {
                self.finish_drop(drop, cached);
            }
            return true;
        }
        false
    }

    fn flush_ime_state_into_queued(&mut self) {
        if !self.ime_state.is_null() {
            let st = unsafe { &mut *self.ime_state };
            for ime_ev in st.events.drain(..) {
                self.queued.push(NativeEvent::Ime(ime_ev));
            }
        }
    }

    fn lookup_key_event(&self, ev: &mut XEventBuf, is_press: bool) -> (c_ulong, String, bool) {
        let mut ks: c_ulong = 0;
        if is_press
            && !self.xic.is_null()
            && let Some(utf8_fn) = self.fns.utf8_lookup_string
        {
            let mut buf = vec![0u8; 64];
            let mut status: c_int = 0;
            let mut n = unsafe {
                utf8_fn(
                    self.xic,
                    (ev as *mut XEventBuf).cast(),
                    buf.as_mut_ptr().cast(),
                    buf.len() as c_int,
                    &mut ks,
                    &mut status,
                )
            };
            if status == X_BUFFER_OVERFLOW && n > 0 && n <= 4096 {
                buf.resize(n as usize, 0);
                n = unsafe {
                    utf8_fn(
                        self.xic,
                        (ev as *mut XEventBuf).cast(),
                        buf.as_mut_ptr().cast(),
                        buf.len() as c_int,
                        &mut ks,
                        &mut status,
                    )
                };
            }
            let text = if matches!(status, X_LOOKUP_CHARS | X_LOOKUP_BOTH) && n > 0 {
                decode_x11_key_bytes(&buf[..(n as usize).min(buf.len())])
            } else {
                String::new()
            };
            let is_ime_commit = status == X_LOOKUP_CHARS && !text.is_empty();
            if status == X_LOOKUP_KEY_SYM {
                return (ks, String::new(), false);
            }
            return (ks, text, is_ime_commit);
        }
        let mut buf = [0u8; 32];
        let n = self.fns.lookup_string.map_or(0, |f| unsafe {
            f(
                (ev as *mut XEventBuf).cast(),
                buf.as_mut_ptr().cast(),
                buf.len() as c_int,
                &mut ks,
                null_mut(),
            )
        });
        let text = if is_press && n > 0 {
            decode_x11_key_bytes(&buf[..(n as usize).min(buf.len())])
        } else {
            String::new()
        };
        (ks, text, false)
    }

    /// Detects X11 synthetic auto-repeat `(KeyRelease, KeyPress)` pairs sharing
    /// identical window, keycode, and server timestamp.
    fn is_auto_repeat_pair(release: &XKeyEvent, next: &XEventBuf, win: c_ulong) -> bool {
        // SAFETY: `XEventBuf` matches `XEvent` alignment and size; `XAnyEvent` is the common prefix.
        let any = next.any();
        if any.ev_type != 2 || any.window != win {
            return false;
        }
        // SAFETY: `ev_type == 2` is `KeyPress`, whose layout is `XKeyEvent`.
        let press = next.key();
        press.keycode == release.keycode && press.time == release.time
    }

    fn drag_button(&mut self, btn: &super::dnd_outbound::XButtonEvent, pressed: bool) {
        use super::dnd_outbound::*;
        if pressed && let Some(press) = x11_pointer_event_from_button(btn) {
            self.last_press = Some(press);
        }
        let (Some(session), Some(conn)) = (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref())
        else {
            return;
        };
        let event = if pressed {
            x11_synthetic_button_press(btn)
        } else {
            self.outbound_drag_lmb_released = true;
            x11_synthetic_button_release(btn)
        };
        if !matches!(
            session.handle_event(conn, &event),
            Ok(matari_audio_drag_and_drop::X11SessionStatus::Active)
        ) {
            self.outbound_drag = None;
            self.outbound_drag_lmb_released = false;
            self.wake.wake();
        }
    }

    fn button_event(&mut self, button: u32, pressed: bool, mods: NativeMods) {
        let (x, y) = self.last_pos;
        if let Some(b) = x11_button(button) {
            if pressed {
                self.buttons_down.insert(b);
                self.queued.push(NativeEvent::PointerDown(b, x, y, mods));
            } else {
                self.buttons_down.remove(b);
                self.queued.push(NativeEvent::PointerUp(b, x, y, mods));
            }
        } else if pressed {
            let (dx, dy) = match button {
                4 => (0., 1.),
                5 => (0., -1.),
                6 => (-1., 0.),
                7 => (1., 0.),
                _ => return,
            };
            self.queued.push(NativeEvent::Wheel(dx, dy, mods));
        }
    }

    fn dispatch_key(&mut self, ev: &mut XEventBuf, is_press: bool) {
        let key_ev = *ev.key();
        self.last_input_time = key_ev.time as u32;

        if !is_press {
            if let Some(peek) = self.fns.peek_event
                && unsafe { (self.fns.pending)(self.dpy) } > 0
            {
                let mut next = XEventBuf([0; 48]);
                // SAFETY: `self.dpy` is live and `next` has `XEvent` alignment and size.
                unsafe { peek(self.dpy, (&mut next as *mut XEventBuf).cast()) };
                if Self::is_auto_repeat_pair(&key_ev, &next, self.win) {
                    self.pending_repeat_key = Some((key_ev.keycode, key_ev.time));
                    return;
                }
            }
            self.pending_repeat_key = None;
        }
        let is_repeat =
            is_press && self.pending_repeat_key.take() == Some((key_ev.keycode, key_ev.time));
        if !self.xic.is_null()
            && (self.keys.accepts_text() || self.has_active_preedit())
            && let Some(fe) = self.fns.filter_event
            && unsafe { fe((ev as *mut XEventBuf).cast(), 0) } != 0
        {
            self.flush_ime_state_into_queued();
            if is_press {
                let _ = self.keys.admit_composing(key_ev.keycode, is_repeat);
            }
            return;
        }
        self.flush_ime_state_into_queued();
        let pre_mods = x11_mods(key_ev.state as i32);
        let (ks, text, is_ime_commit) = self.lookup_key_event(ev, is_press);
        if is_ime_commit && !self.ime_state.is_null() {
            let _ = self.keys.admit_composing(key_ev.keycode, is_repeat);
            unsafe {
                let st = &mut *self.ime_state;
                st.clear();
                st.events.push(NativeImeEvent::Commit(text));
            }
            self.flush_ime_state_into_queued();
            return;
        }
        let is_mod = X11ModTracker::is_modifier_keysym(ks);
        let mods = self.mod_tracker.on_key(pre_mods, ks, is_press);
        let raw_key = x11_keysym(ks, &text);
        let code = crate::keys::physical_key_from_evdev(key_ev.keycode.saturating_sub(8));
        let (kept, key) = self.keys.admit_and_resolve_key(
            Some(key_ev.keycode),
            raw_key,
            &text,
            mods,
            is_press,
            is_repeat,
        );
        if is_mod {
            if !kept {
                self.forward_raw_key(ev);
            }
            if !is_repeat {
                self.queued.push(NativeEvent::ModifiersChanged(mods));
            }
        } else if !kept {
            self.forward_raw_key(ev);
            self.queued.pass_key(key, mods, is_press, None);
        } else {
            self.queued
                .kept_key(key, code, text, mods, is_press, is_repeat);
        }
    }

    fn dispatch_xi2(&mut self, c: &XGenericEventCookie) {
        match c.evtype {
            XI_DEVICE_CHANGED => {
                let dce = unsafe { &*c.data.cast::<XiDeviceChangedEvent>() };
                if let Some(scroll) = self.xi2_scroll.as_mut() {
                    unsafe {
                        xi2_load_classes(scroll, dce.sourceid, dce.classes, dce.num_classes);
                        if dce.deviceid != dce.sourceid {
                            xi2_load_classes(scroll, dce.deviceid, dce.classes, dce.num_classes);
                        }
                    }
                }
            }
            XI_MOTION => {
                let dev = unsafe { &*c.data.cast::<XiDeviceEvent>() };
                if dev.event == self.win {
                    self.last_input_time = dev.time as u32;
                    let mods = x11_mods(dev.mods.effective);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (dev.event_x as f32, dev.event_y as f32);
                    let moved =
                        (x - self.last_pos.0).abs() > 1e-4 || (y - self.last_pos.1).abs() > 1e-4;
                    self.last_pos = (x, y);
                    let (mut sdx, mut sdy) = (0.0f32, 0.0f32);
                    let mut saw_scroll_val = false;
                    if let Some(scroll) = self.xi2_scroll.as_mut()
                        && dev.valuators.mask_len > 0
                        && !dev.valuators.mask.is_null()
                        && !dev.valuators.values.is_null()
                    {
                        let mask = unsafe {
                            std::slice::from_raw_parts(
                                dev.valuators.mask,
                                dev.valuators.mask_len as usize,
                            )
                        };
                        let mut val_idx = 0usize;
                        for (byte_i, &byte) in mask.iter().enumerate() {
                            if byte == 0 {
                                continue;
                            }
                            for bit in 0..8usize {
                                if (byte & (1u8 << bit)) != 0 {
                                    let num = (byte_i * 8 + bit) as i32;
                                    let val = unsafe { *dev.valuators.values.add(val_idx) };
                                    val_idx += 1;
                                    if let Some((dx, dy)) = scroll.on_motion_valuator(
                                        dev.sourceid,
                                        dev.deviceid,
                                        num,
                                        val,
                                    ) {
                                        saw_scroll_val = true;
                                        sdx += dx;
                                        sdy += dy;
                                    }
                                }
                            }
                        }
                    }
                    if moved || !saw_scroll_val {
                        self.queued.push(NativeEvent::PointerMove(x, y, mods));
                    }
                    if sdx.abs() > 1e-6 || sdy.abs() > 1e-6 {
                        self.queued.push(NativeEvent::Wheel(sdx, sdy, mods));
                    }
                }
            }
            XI_BUTTON_PRESS | XI_BUTTON_RELEASE => {
                let dev = unsafe { &*c.data.cast::<XiDeviceEvent>() };
                if dev.event == self.win {
                    let is_press = c.evtype == XI_BUTTON_PRESS;
                    self.last_input_time = dev.time as u32;
                    let btn = dev.detail.max(0) as u32;
                    let emulated = (dev.flags & XI_POINTER_EMULATED) != 0;
                    let mods = x11_mods(dev.mods.effective);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (dev.event_x as f32, dev.event_y as f32);
                    self.last_pos = (x, y);
                    if btn == 1 {
                        let synth_btn = super::dnd_outbound::XButtonEvent {
                            ev_type: if is_press { 4 } else { 5 },
                            serial: dev.serial,
                            send_event: dev.send_event,
                            display: dev.display,
                            window: dev.event,
                            root: dev.root,
                            subwindow: dev.child,
                            time: dev.time,
                            x: dev.event_x.round() as c_int,
                            y: dev.event_y.round() as c_int,
                            x_root: dev.root_x.round() as c_int,
                            y_root: dev.root_y.round() as c_int,
                            state: dev.mods.effective as c_uint,
                            button: btn,
                            same_screen: 1,
                        };
                        self.drag_button(&synth_btn, is_press);
                    }
                    let suppress = matches!(btn, 4..=7)
                        && self.xi2_scroll.as_ref().is_some_and(|s| {
                            s.should_suppress_legacy_scroll_button(
                                dev.sourceid,
                                dev.deviceid,
                                btn,
                                emulated,
                                dev.send_event != 0,
                            )
                        });
                    if !suppress {
                        self.button_event(btn, is_press, mods);
                    }
                }
            }
            _ => {}
        }
    }

    fn pump_x11_events(&mut self) {
        self.flush_ime_state_into_queued();
        if self.close_pending {
            self.close_pending = false;
            self.queued.push(NativeEvent::CloseRequested);
            return;
        }
        if self.destroyed || self.disconnected {
            return;
        }
        let mut ev = XEventBuf([0; 48]);
        let mut saw_parent_configure: Option<(u32, u32)> = None;
        let mut child_configure: Option<(u32, u32)> = None;
        while unsafe { (self.fns.pending)(self.dpy) } > 0 {
            unsafe { (self.fns.next_event)(self.dpy, (&mut ev as *mut XEventBuf).cast()) };
            let any = ev.any();
            let (ev_win, ev_type) = (any.window, any.ev_type);
            if ev_type == 35
                && self.xi2_opcode != 0
                && let (Some(get_data), Some(free_data)) =
                    (self.fns.get_event_data, self.fns.free_event_data)
            {
                let cookie = (&mut ev as *mut XEventBuf).cast::<XGenericEventCookie>();
                if unsafe { get_data(self.dpy, cookie) } != 0 {
                    let c = unsafe { &*cookie };
                    if c.extension == self.xi2_opcode && !c.data.is_null() {
                        self.dispatch_xi2(c);
                    }
                    unsafe { free_data(self.dpy, cookie) };
                }
                continue;
            }
            if matches!(ev_type, 2 | 3) && ev_win == self.win {
                self.dispatch_key(&mut ev, ev_type == 2);
                continue;
            }
            if !self.xic.is_null()
                && let Some(fe) = self.fns.filter_event
                && unsafe { fe((&mut ev as *mut XEventBuf).cast(), 0) } != 0
            {
                self.flush_ime_state_into_queued();
                continue;
            }
            self.flush_ime_state_into_queued();
            if ev_type == 22 && self.parent != 0 && ev_win == self.parent {
                let cfg = ev.configure();
                saw_parent_configure = Some((cfg.width.max(1) as u32, cfg.height.max(1) as u32));
                continue;
            }
            if ev_type == 28 {
                let prop_ev = ev.property();
                let is_rm_change =
                    ev_win == self.root_win && self.atom_rm != 0 && prop_ev.atom == self.atom_rm;
                let is_xsettings_change = self.xsettings_owner != 0
                    && ev_win == self.xsettings_owner
                    && self.atom_xsettings_settings != 0
                    && prop_ev.atom == self.atom_xsettings_settings;
                if is_rm_change || is_xsettings_change {
                    self.apply_os_scale_change();
                    continue;
                }
                if ev_win == self.root_win {
                    continue;
                }
            }
            if ev_type == 33 && ev_win == self.root_win {
                let cm = ev.client_message();
                if self.atom_manager != 0
                    && cm.message_type == self.atom_manager
                    && self.atom_xsettings_sel != 0
                    && (cm.data[1] as c_ulong) == self.atom_xsettings_sel
                {
                    self.subscribe_xsettings_owner(Some(cm.data[2] as u32));
                    self.apply_os_scale_change();
                }
                continue;
            }
            if ev_type == 33 && self.xdnd_proxy_win != 0 && ev_win == self.xdnd_proxy_win {
                let cm = ev.client_message();
                let _ = self.handle_xdnd(cm);
                continue;
            }
            if ev_type == 17 {
                // SAFETY: `ev_type == 17` is `DestroyNotify`, whose layout is `XDestroyWindowEvent`.
                let dev = ev.destroy();
                if dev.window == self.win {
                    self.destroyed = true;
                    // Clear local input/IME state only — avoid blocking Xlib `Xutf8ResetIC`
                    // after the X window is already destroyed.
                    self.reset_input(ResetReason::Destroyed);
                    return;
                }
                if self.xsettings_owner != 0 && dev.window == self.xsettings_owner {
                    self.xsettings_owner = 0;
                }
                continue;
            }
            if ev_type == 15 {
                // SAFETY: `ev_type == 15` is `VisibilityNotify`, whose layout is `XVisibilityEvent`.
                let vev = ev.visibility();
                if vev.window == self.win {
                    self.mapped = Some(true);
                    // X11 `VisibilityFullyObscured == 2`.
                    self.visibility_obscured = Some(vev.state == 2);
                }
                continue;
            }
            if self.shm_completion_event_type == Some(ev_type) {
                let comp = ev.shm_completion();
                self.handle_shm_completion_event(comp.shmseg, comp.serial);
                continue;
            }
            if self.xrandr_event_base == Some(ev_type) {
                self.xrandr_crtcs = query_xrandr_crtcs(self.dpy, self.root_win);
                self.sync_refresh_hz_for_window(None);
                continue;
            }
            if ev_type == 18 {
                // SAFETY: `ev_type == 18` is `UnmapNotify`, whose layout is `XUnmapEvent`.
                let uev = ev.unmap();
                if uev.window == self.win {
                    self.mapped = Some(false);
                    self.visibility_obscured = None;
                    self.reset_input(ResetReason::Unmapped);
                    self.reset_xic_preedit();
                }
                continue;
            }
            if ev_type == 21 {
                // SAFETY: `ev_type == 21` is `ReparentNotify`, whose layout is `XReparentEvent`.
                let rev = ev.reparent();
                if rev.window == self.win
                    && self.parent != 0
                    && rev.parent != 0
                    && rev.parent != self.root_win
                    && rev.parent != self.parent
                {
                    self.parent = rev.parent;
                    self.select_input_checked(self.parent, 0x0002_0000);
                    self.last_parent_size = self.query_window_geometry(self.parent);
                }
                if self.parent != 0 && (ev_win == self.win || ev_win == self.parent) {
                    self.install_xdnd_proxy();
                }
                if self.xrandr_crtcs.len() > 1 {
                    self.sync_refresh_hz_for_window(None);
                }
                continue;
            }
            if ev_type == 19 {
                // SAFETY: `ev_type == 19` is `MapNotify`, whose layout is `XMapEvent`.
                let mev = ev.map();
                if mev.window == self.win {
                    self.mapped = Some(true);
                }
                if self.parent != 0 && (ev_win == self.win || ev_win == self.parent) {
                    self.install_xdnd_proxy();
                    if ev_win != self.win {
                        continue;
                    }
                }
            }
            if ev_win != self.win {
                continue;
            }
            match ev_type {
                4 | 5 => {
                    let btn = ev.button();
                    let pressed = ev_type == 4;
                    self.last_input_time = btn.time as u32;
                    if btn.button == 1 {
                        self.drag_button(btn, pressed);
                    }
                    let mods = x11_mods(btn.state as i32);
                    self.mod_tracker.reconcile(mods);
                    self.last_pos = (btn.x as f32, btn.y as f32);
                    let suppress = matches!(btn.button, 4..=7)
                        && btn.send_event == 0
                        && self
                            .xi2_scroll
                            .as_ref()
                            .is_some_and(Xi2ScrollState::has_any_scroll_valuators);
                    if !suppress {
                        self.button_event(btn.button, pressed, mods);
                    }
                }
                6 => {
                    let mot = ev.motion();
                    let mods = x11_mods(mot.state as i32);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (mot.x as f32, mot.y as f32);
                    self.last_pos = (x, y);
                    self.queued.push(NativeEvent::PointerMove(x, y, mods));
                }
                7 => {
                    if let Some(scroll) = self.xi2_scroll.as_mut() {
                        if let Some(xi2) = xi2_fns() {
                            xi2_refresh_scroll_baselines(self.dpy, xi2, scroll);
                        } else {
                            scroll.reset_baselines();
                        }
                    }
                    self.queued.push(NativeEvent::PointerEnter);
                }
                8 => {
                    if let Some(scroll) = self.xi2_scroll.as_mut() {
                        scroll.reset_baselines();
                    }
                    self.queued.push(NativeEvent::PointerLeave);
                }
                9 => {
                    let xf = ev.focus();
                    if !x11_is_real_focus_event(xf.detail) {
                        continue;
                    }
                    self.focus_gained();
                }
                10 => {
                    let xf = ev.focus();
                    if !x11_is_real_focus_event(xf.detail) {
                        continue;
                    }
                    self.focus_lost();
                }
                12 => self.queued.push(NativeEvent::Expose),
                22 => {
                    let cfg = ev.configure();
                    let w = cfg.width.max(1) as u32;
                    let h = cfg.height.max(1) as u32;
                    child_configure = Some((w, h));
                    if self.xrandr_crtcs.len() > 1 {
                        let root_hint = if cfg.send_event != 0 && self.parent == 0 {
                            Some((cfg.x, cfg.y, w, h))
                        } else {
                            None
                        };
                        self.sync_refresh_hz_for_window(root_hint);
                    }
                }
                30 => self.serve_selection_request(ev.selection_request()),
                31 => self.selection_notify(ev.selection()),
                33 => {
                    let cm = ev.client_message();
                    if !self.handle_xdnd(cm) {
                        match classify_x11_client_message(
                            cm.format,
                            cm.message_type,
                            &cm.data,
                            self.atom_wm_protocols,
                            self.atom_wm_delete,
                            self.atom_wm_take_focus,
                            self.atom_xembed,
                        ) {
                            X11ClientMessageAction::CloseRequested => {
                                self.queued.push(NativeEvent::CloseRequested);
                            }
                            X11ClientMessageAction::TakeFocus { timestamp } => {
                                if timestamp != 0 {
                                    self.last_input_time = timestamp;
                                }
                                self.set_input_focus_window(self.win, timestamp);
                                if !self.xic.is_null()
                                    && let Some(f) = self.fns.set_ic_focus
                                {
                                    // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`.
                                    unsafe { f(self.xic) };
                                }
                            }
                            X11ClientMessageAction::FocusChanged { focused, timestamp } => {
                                if timestamp != 0 {
                                    self.last_input_time = timestamp;
                                }
                                if focused {
                                    self.focus_gained();
                                } else {
                                    self.focus_lost();
                                }
                            }
                            X11ClientMessageAction::Ignore => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((w, h)) = self.pending_dock_resize.take() {
            self.queued.push(NativeEvent::Resize(w, h));
        }
        if self.parent != 0 {
            if let Some(fallback_parent) = saw_parent_configure {
                let recheck = self.deferred_parent_resize.take().is_some();
                // Read the parent window's LIVE server geometry via GetGeometry rather than
                // trusting potentially stale ConfigureNotify payloads in the event queue.
                let parent_size = self
                    .query_window_geometry(self.parent)
                    .unwrap_or(fallback_parent);
                self.apply_observed_parent_size(parent_size, recheck);
                // 09-01: Move-only embedded parent configures do not change size, so explicitly
                // recompute the active CRTC refresh rate via `XTranslateCoordinates`.
                if self.xrandr_crtcs.len() > 1 {
                    self.sync_refresh_hz_for_window(None);
                }
            } else if !self.pending_host_resize
                && let Some(deferred) = self.deferred_parent_resize
            {
                let now = std::time::Instant::now();
                self.prune_host_resize_echo(now);
                // If `deferred` was parked solely because it matched a still-active superseded
                // host-issued size, wait until the echo window expires (or a new configure arrives)
                // so idle polls do not issue repeated XCB round-trips while waiting out the window.
                let still_superseded = self.host_target_size.is_some()
                    && self.recent_host_sizes.iter().any(|(sz, _)| *sz == deferred);
                if !still_superseded {
                    self.deferred_parent_resize = None;
                    let parent_size = self.query_window_geometry(self.parent).unwrap_or(deferred);
                    self.apply_observed_parent_size(parent_size, true);
                }
            } else if let Some(fallback_child) = child_configure
                && self.pending_win_resize.is_none()
                && fallback_child != self.applied_win_size
            {
                // Host resized our child window directly (no pending host/parent resize).
                let child_size = self
                    .query_window_geometry(self.win)
                    .unwrap_or(fallback_child);
                if child_size != self.applied_win_size && child_size != (self.cur_w, self.cur_h) {
                    (self.cur_w, self.cur_h) = child_size;
                    self.applied_win_size = child_size;
                    self.queued
                        .push(NativeEvent::Resize(child_size.0, child_size.1));
                }
            }
        } else if let Some(fallback_win) = child_configure {
            let win_size = self.query_window_geometry(self.win).unwrap_or(fallback_win);
            if win_size != (self.cur_w, self.cur_h) {
                (self.cur_w, self.cur_h) = win_size;
                self.applied_win_size = win_size;
                self.queued
                    .push(NativeEvent::Resize(win_size.0, win_size.1));
            }
        }
        self.pump_outbound_drag();
    }

    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        self.pump_x11_events();
        if let Some(drop) = self
            .pending_drop
            .take_if(|d| std::time::Instant::now() >= d.deadline)
        {
            self.finish_drop(drop, Vec::new());
        }
        self.queued.drain_into(out);
    }

    fn sync_refresh_hz_for_window(&mut self, root_rect_hint: Option<(i32, i32, u32, u32)>) {
        if self.xrandr_crtcs.is_empty() || self.destroyed || self.disconnected {
            return;
        }
        let rect = if let Some(hint) = root_rect_hint {
            hint
        } else if let Some(tc) = self.fns.translate_coords
            && self.root_win != 0
            && self.win != 0
        {
            let mut rx: c_int = 0;
            let mut ry: c_int = 0;
            let mut child: c_ulong = 0;
            // SAFETY: `self.dpy` is live; output pointers are valid stack locals.
            let ok = unsafe {
                tc(
                    self.dpy,
                    self.win,
                    self.root_win,
                    0,
                    0,
                    &mut rx,
                    &mut ry,
                    &mut child,
                )
            };
            if ok != 0 {
                (rx, ry, self.cur_w.max(1), self.cur_h.max(1))
            } else {
                (0, 0, self.cur_w.max(1), self.cur_h.max(1))
            }
        } else {
            (0, 0, self.cur_w.max(1), self.cur_h.max(1))
        };
        if let Some(new_hz) = pick_x11_crtc_refresh_hz(&self.xrandr_crtcs, rect)
            && (new_hz - self.refresh_hz).abs() > 0.05
        {
            self.refresh_hz = new_hz;
            self.queued.push(NativeEvent::DisplayMetricsChanged {
                refresh_hz: new_hz,
                scale: self.scale_state.effective(),
            });
        }
    }

    fn ensure_shm_slot(&mut self, idx: usize, w: u32, h: u32) -> bool {
        if self.shm_disabled {
            return false;
        }
        let (Some(fns), Some(xcb)) = (self.shm_fns.as_ref(), self.xcb.as_ref()) else {
            return false;
        };
        if self.shm_bufs[idx]
            .as_ref()
            .is_some_and(|b| b.width == w && b.height == h && b.attached)
        {
            return true;
        }
        if let Some(old) = self.shm_bufs[idx].take() {
            old.destroy(self.dpy, self.fns.flush, Some(xcb));
        }
        self.shm_damage.invalidate_slot(idx);
        let mut info = Box::new(XShmSegmentInfo {
            shmseg: 0,
            shmid: -1,
            shmaddr: null_mut(),
            read_only: 0,
        });
        let img = unsafe {
            (fns.create_image)(
                self.dpy,
                self.visual,
                self.depth,
                2,
                null_mut(),
                info.as_mut(),
                w,
                h,
            )
        };
        if img.is_null() {
            self.shm_disabled = true;
            return false;
        }
        let Some(size) = (unsafe {
            shm_image_matches_packed_rgba32(
                (*img).bits_per_pixel,
                (*img).bytes_per_line,
                (*img).height,
                w,
                h,
            )
        }) else {
            unsafe {
                if let Some(d) = (*img).f.destroy_image {
                    d(img);
                }
            }
            self.shm_disabled = true;
            return false;
        };
        let shmid = unsafe { shmget(IPC_PRIVATE, size, IPC_CREAT | 0o600) };
        if shmid < 0 {
            unsafe {
                if let Some(d) = (*img).f.destroy_image {
                    d(img);
                }
            }
            self.shm_disabled = true;
            return false;
        }
        let addr = unsafe { shmat(shmid, null(), 0) };
        if addr.is_null() || addr == (-1isize) as *mut c_void {
            unsafe {
                shmctl(shmid, IPC_RMID, null_mut());
                if let Some(d) = (*img).f.destroy_image {
                    d(img);
                }
            }
            self.shm_disabled = true;
            return false;
        }
        info.shmid = shmid;
        info.shmaddr = addr.cast();
        info.read_only = 0;
        unsafe {
            (*img).data = addr.cast();
        }

        let attached = {
            self.flush();
            if let Some(seg) = xcb.shm_attach_checked(shmid as u32, false) {
                info.shmseg = c_ulong::from(seg);
                true
            } else {
                false
            }
        };
        // Mark segment for automatic kernel reclaim once both server and client detach.
        unsafe { shmctl(shmid, IPC_RMID, null_mut()) };
        if !attached {
            unsafe {
                (*img).data = null_mut();
                if let Some(d) = (*img).f.destroy_image {
                    d(img);
                }
                shmdt(addr);
            }
            self.shm_disabled = true;
            return false;
        }
        self.shm_bufs[idx] = Some(XShmBuffer {
            image: img,
            info,
            width: w,
            height: h,
            size,
            attached: true,
            pending_serial: None,
        });
        true
    }

    fn handle_shm_completion_event(&mut self, shmseg: c_ulong, serial: c_ulong) {
        for slot in self.shm_bufs.iter_mut().flatten() {
            if slot.info.shmseg == shmseg
                && x11_shm_completion_releases_slot(slot.pending_serial, serial)
            {
                slot.pending_serial = None;
            }
        }
    }

    fn retire_mit_shm(&mut self) {
        self.shm_disabled = true;
        for slot in &mut self.shm_bufs {
            if let Some(old) = slot.take() {
                old.destroy(self.dpy, self.fns.flush, self.xcb.as_ref());
            }
        }
        self.shm_damage.invalidate_all();
    }

    fn pick_shm_slot(&mut self) -> usize {
        let primary = self.next_shm_slot & 1;
        let secondary = 1 - primary;
        let is_free =
            |buf: &Option<XShmBuffer>| buf.as_ref().is_none_or(|b| b.pending_serial.is_none());
        if is_free(&self.shm_bufs[primary]) {
            return primary;
        }
        if is_free(&self.shm_bufs[secondary]) {
            return secondary;
        }
        // Non-blocking drain of any already-arrived `XShmCompletionEvent`s before falling back to sync.
        self.pump_x11_events();
        if is_free(&self.shm_bufs[primary]) {
            return primary;
        }
        if is_free(&self.shm_bufs[secondary]) {
            return secondary;
        }
        // Bounded backpressure fallback: both SHM slots are still being read by the X server.
        // Caller guarantees `self.fns.sync` is `Some` whenever MIT-SHM is active (P1-02).
        if let Some(xsync) = self.fns.sync {
            // SAFETY: `self.dpy` is a live Xlib Display.
            unsafe { xsync(self.dpy, 0) };
            self.present_xsync_count = self.present_xsync_count.saturating_add(1);
        }
        // P1-01: Drain any `XShmCompletionEvent`s that arrived into Xlib's queue during `XSync`
        // before resetting slot state so stale queued completions cannot release a newer upload.
        self.pump_x11_events();
        for slot in self.shm_bufs.iter_mut().flatten() {
            slot.pending_serial = None;
        }
        primary
    }

    #[cfg(test)]
    pub(super) fn uses_mit_shm(&self) -> bool {
        self.shm_bufs
            .iter()
            .any(|b| b.as_ref().is_some_and(|s| s.attached))
    }

    #[cfg(test)]
    pub(super) fn last_present_stats(&self) -> (usize, usize, usize, usize) {
        (
            self.last_present_converted_pixels,
            self.last_present_blitted_pixels,
            self.last_present_rect_count,
            self.present_xsync_count,
        )
    }

    #[allow(dead_code)]
    pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(w, h, rgba, super::CpuAlphaMode::Straight, None)
    }

    #[allow(dead_code)]
    pub(super) fn present_rgba8_with_alpha(
        &mut self,
        w: u32,
        h: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
    ) -> Result<(), WindowError> {
        self.present_rgba8_damage_with_alpha(w, h, rgba, alpha, None)
    }

    pub(super) fn present_rgba8_damage_with_alpha(
        &mut self,
        w: u32,
        h: u32,
        rgba: &[u8],
        alpha: super::CpuAlphaMode,
        damage: Option<&[[u32; 4]]>,
    ) -> Result<(), WindowError> {
        if self.destroyed || self.disconnected {
            return Err(WindowError::PresentFailed);
        }
        let surface_alpha = x11_cpu_surface_alpha(self.depth);
        // R2: issue any deferred child XResizeWindow right before blitting into the same X11
        // request batch so the window geometry updates atomically with the freshly rendered pixels.
        self.flush_pending_win_resize(false);
        // P1-02: Never use MIT-SHM without `XSync`; retire cleanly to `XPutImage` if unavailable.
        if !self.shm_disabled && self.fns.sync.is_none() {
            self.retire_mit_shm();
        }
        if !self.shm_disabled
            && self.fns.sync.is_some()
            && self.shm_fns.is_some()
            && self.xcb.is_some()
        {
            let idx = self.pick_shm_slot();
            if self.ensure_shm_slot(idx, w, h) {
                let (copy_plan, surface_plan) = self.shm_damage.plan_slot(idx, w, h, alpha, damage);
                if surface_plan.is_empty() {
                    self.last_present_converted_pixels = 0;
                    self.last_present_blitted_pixels = 0;
                    self.last_present_rect_count = 0;
                    return Ok(());
                }
                let completion_enabled =
                    self.shm_completion_event_type.is_some() && self.fns.next_request.is_some();
                let mut shm_ok = false;
                let mut converted_px = 0usize;
                let mut blitted_px = 0usize;
                let mut rect_count = 0usize;
                if let (Some(fns), Some(shm)) = (self.shm_fns.as_ref(), self.shm_bufs[idx].as_mut())
                    && shm.size >= rgba.len()
                {
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(shm.info.shmaddr.cast::<u8>(), rgba.len())
                    };
                    let stride = (w as usize).saturating_mul(4);
                    converted_px = rgba8_to_bgra8_for_surface_plan(
                        rgba,
                        (w, h),
                        dst,
                        stride,
                        &copy_plan,
                        alpha,
                        surface_alpha,
                    );
                    let full_rect = [[0, 0, w, h]];
                    let blit_rects: &[[u32; 4]] = match &surface_plan {
                        CpuDamagePlan::Full => &full_rect,
                        CpuDamagePlan::Rects(rects) => rects.as_slice(),
                        CpuDamagePlan::Empty => &[],
                    };
                    rect_count = blit_rects.len();
                    shm_ok = !blit_rects.is_empty();
                    let mut completion_serial: Option<c_ulong> = None;
                    for (ri, &[rx, ry, rw, rh]) in blit_rects.iter().enumerate() {
                        let is_completion_rect = completion_enabled && ri + 1 == blit_rects.len();
                        let send_event = c_int::from(is_completion_rect);
                        if is_completion_rect && let Some(next_req) = self.fns.next_request {
                            // SAFETY: `self.dpy` is live; `XNextRequest` returns the exact X11
                            // sequence number assigned to the immediately following `XShmPutImage`.
                            completion_serial = Some(unsafe { next_req(self.dpy) });
                        }
                        let status = unsafe {
                            (fns.put_image)(
                                self.dpy,
                                self.win,
                                self.gc,
                                shm.image,
                                rx as c_int,
                                ry as c_int,
                                rx as c_int,
                                ry as c_int,
                                rw,
                                rh,
                                send_event,
                            )
                        };
                        if !shm_put_image_succeeded(status) {
                            shm_ok = false;
                            break;
                        }
                        blitted_px =
                            blitted_px.saturating_add((rw as usize).saturating_mul(rh as usize));
                    }
                    if shm_ok && completion_enabled {
                        shm.pending_serial = completion_serial;
                    }
                }
                if shm_ok {
                    if completion_enabled {
                        // Steady-state non-blocking flush: completion is tracked asynchronously
                        // via exact request-serial `XShmCompletionEvent` on the double-buffered slot.
                        unsafe { (self.fns.flush)(self.dpy) };
                    } else if let Some(xsync) = self.fns.sync {
                        // SAFETY: `self.dpy` is live; guaranteed `Some` when MIT-SHM is active.
                        unsafe { xsync(self.dpy, 0) };
                        self.present_xsync_count = self.present_xsync_count.saturating_add(1);
                    }
                    self.shm_damage
                        .mark_presented(idx, w, h, alpha, &surface_plan);
                    self.next_shm_slot = 1 - idx;
                    self.last_present_converted_pixels = converted_px;
                    self.last_present_blitted_pixels = blitted_px;
                    self.last_present_rect_count = rect_count;
                    return Ok(());
                }
                // XShmPutImage returns Status 0 on failure: retire MIT-SHM and fall back cleanly
                // to standard XPutImage (returning `Err(PresentFailed)` if fallback also fails).
                self.retire_mit_shm();
            }
        }
        if self.bgra_size != (w, h) || self.bgra.len() != rgba.len() {
            self.bgra.resize(rgba.len(), 0);
            self.bgra_size = (w, h);
            self.bgra_damage.invalidate_all();
        }
        let (copy_plan, surface_plan) = self.bgra_damage.plan_slot(0, w, h, alpha, damage);
        if surface_plan.is_empty() {
            self.last_present_converted_pixels = 0;
            self.last_present_blitted_pixels = 0;
            self.last_present_rect_count = 0;
            return Ok(());
        }
        let converted_px = rgba8_to_bgra8_for_surface_plan(
            rgba,
            (w, h),
            &mut self.bgra,
            (w as usize).saturating_mul(4),
            &copy_plan,
            alpha,
            surface_alpha,
        );
        let img = unsafe {
            (self.fns.create_image)(
                self.dpy,
                self.visual,
                self.depth,
                2,
                0,
                self.bgra.as_mut_ptr().cast(),
                w,
                h,
                32,
                0,
            )
        };
        if img.is_null() {
            return Err(WindowError::PresentFailed);
        }
        let full_rect = [[0, 0, w, h]];
        let blit_rects: &[[u32; 4]] = match &surface_plan {
            CpuDamagePlan::Full => &full_rect,
            CpuDamagePlan::Rects(rects) => rects.as_slice(),
            CpuDamagePlan::Empty => &[],
        };
        let mut blitted_px = 0usize;
        unsafe {
            for &[rx, ry, rw, rh] in blit_rects {
                (self.fns.put_image)(
                    self.dpy,
                    self.win,
                    self.gc,
                    img,
                    rx as c_int,
                    ry as c_int,
                    rx as c_int,
                    ry as c_int,
                    rw,
                    rh,
                );
                blitted_px = blitted_px.saturating_add((rw as usize).saturating_mul(rh as usize));
            }
            (self.fns.flush)(self.dpy);
            (*img).data = null_mut();
            if let Some(d) = (*img).f.destroy_image {
                d(img);
            }
        }
        self.bgra_damage
            .mark_presented(0, w, h, alpha, &surface_plan);
        self.last_present_converted_pixels = converted_px;
        self.last_present_blitted_pixels = blitted_px;
        self.last_present_rect_count = blit_rects.len();
        Ok(())
    }

    fn query_window_geometry(&self, drawable: c_ulong) -> Option<(u32, u32)> {
        if drawable == 0 || self.destroyed || self.disconnected {
            return None;
        }
        if let Some(xcb) = self.xcb.as_ref() {
            // Flush pending Xlib output before querying via the shared XCB connection so any prior
            // XResizeWindow is visible on the server, and return directly without falling through
            // to unguarded Xlib (a destroyed parent returns BadDrawable cleanly via XCB instead of
            // tripping Xlib's fatal default error handler).
            // SAFETY: `self.dpy` is open (`!destroyed && !disconnected`).
            self.flush();
            return xcb.get_geometry(drawable as u32);
        }
        // Never invoke unguarded Xlib XGetGeometry on an external host parent window that can be
        // destroyed asynchronously; restrict the fallback to our own live child/top-level window.
        if drawable != self.win {
            return None;
        }
        let gg = self.fns.get_geometry?;
        let (mut root, mut x, mut y, mut w, mut h, mut bw, mut depth) = (
            0 as c_ulong,
            0 as c_int,
            0 as c_int,
            0 as c_uint,
            0 as c_uint,
            0 as c_uint,
            0 as c_uint,
        );
        // SAFETY: `self.dpy` and `self.win` are live (`!destroyed && !disconnected`) and all
        // out-pointers are stack locals.
        let ok = unsafe {
            gg(
                self.dpy,
                drawable,
                &raw mut root,
                &raw mut x,
                &raw mut y,
                &raw mut w,
                &raw mut h,
                &raw mut bw,
                &raw mut depth,
            )
        };
        (ok != 0 && w > 0 && h > 0).then_some((w, h))
    }

    fn flush_pending_win_resize(&mut self, sync: bool) {
        if self.destroyed || self.disconnected {
            self.pending_win_resize = None;
            self.pending_host_resize = false;
            return;
        }
        let Some((w, h)) = self.pending_win_resize.take() else {
            self.pending_host_resize = false;
            return;
        };
        self.pending_host_resize = false;
        if (w, h) == self.applied_win_size {
            return;
        }
        // SAFETY: `self.dpy` and `self.win` are live (`!destroyed && !disconnected`).
        unsafe {
            (self.fns.resize_win)(self.dpy, self.win, w, h);
            if sync {
                if let Some(xsync) = self.fns.sync {
                    xsync(self.dpy, 0);
                } else {
                    (self.fns.flush)(self.dpy);
                }
            }
        }
        self.applied_win_size = (w, h);
    }

    pub(super) fn prepare_gpu_present(&mut self, _phys_w: u32, _phys_h: u32) {
        // R2: apply any pending child XResizeWindow and sync right before GPU presentation so the
        // swapchain queries and presents against the matching X11 window geometry atomically.
        self.flush_pending_win_resize(true);
    }

    fn clear_host_resize_echo(&mut self) {
        self.host_target_size = None;
        self.recent_host_sizes.clear();
    }

    fn prune_host_resize_echo(&mut self, now: std::time::Instant) {
        self.recent_host_sizes
            .retain(|(_, ts)| now.saturating_duration_since(*ts) < HOST_RESIZE_ECHO_WINDOW);
        if self
            .host_target_size
            .is_some_and(|(_, ts)| now.saturating_duration_since(ts) >= HOST_RESIZE_ECHO_WINDOW)
        {
            self.clear_host_resize_echo();
        }
    }

    fn apply_observed_parent_size(&mut self, parent_size: (u32, u32), force_recheck: bool) {
        let parent_changed = force_recheck || self.last_parent_size != Some(parent_size);
        self.last_parent_size = Some(parent_size);
        self.prune_host_resize_echo(std::time::Instant::now());
        if self.pending_host_resize {
            if parent_size == (self.cur_w, self.cur_h) {
                self.pending_host_resize = false;
                self.deferred_parent_resize = None;
                self.clear_host_resize_echo();
            } else if parent_changed {
                self.deferred_parent_resize = Some(parent_size);
            }
            return;
        }
        if let Some((newest_target, _)) = self.host_target_size {
            if parent_size == newest_target {
                self.clear_host_resize_echo();
                if parent_size == (self.cur_w, self.cur_h) {
                    return;
                }
            } else if self
                .recent_host_sizes
                .iter()
                .any(|(sz, _)| *sz == parent_size)
            {
                // Lagging parent ConfigureNotify matching a superseded recent host-issued size:
                // ignore without bouncing the child backward, but park for recheck once the echo
                // window expires so a coalesced drag-back to `w1` without seeing `w2` never sticks.
                if parent_size != (self.cur_w, self.cur_h) {
                    self.deferred_parent_resize = Some(parent_size);
                }
                return;
            } else if parent_changed {
                // Brand-new parent size unrelated to superseded host sizes: real host drag.
                self.clear_host_resize_echo();
            }
        }
        if parent_changed && parent_size != (self.cur_w, self.cur_h) {
            (self.cur_w, self.cur_h) = parent_size;
            // R2: stage the child XResizeWindow for atomic execution on present.
            self.pending_win_resize = Some(parent_size);
            self.queued
                .push(NativeEvent::Resize(parent_size.0, parent_size.1));
        }
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        (self.cur_w, self.cur_h) = (w, h);
        if self.destroyed || self.disconnected {
            return;
        }
        if self.parent != 0 {
            // Snapshot the parent's current server geometry so stale queued ConfigureNotify events
            // for an unchanged parent cannot pull the child back, while still allowing genuine
            // subsequent parent resizes to be tracked.
            if let Some(pg) = self.query_window_geometry(self.parent) {
                self.last_parent_size = Some(pg);
            }
            // R1-a: if the child window is already at `(w, h)`, no present is needed; clear any
            // pending state without arming `pending_host_resize` so an idle UI never swallows the
            // next real parent drag.
            if (w, h) == self.applied_win_size {
                self.pending_win_resize = None;
                self.pending_host_resize = false;
                self.deferred_parent_resize = None;
                return;
            }
            // R1-b: track superseded recent host-issued sizes within a short window (64 entries
            // covers 300 ms at 125+ Hz) so lagging parent ConfigureNotify echoes arriving after a
            // newer size presented do not bounce the child backward during grip drags.
            const MAX_RECENT_HOST_SIZES: usize = 64;
            let now = std::time::Instant::now();
            self.prune_host_resize_echo(now);
            if let Some((prev_sz, _)) = self.host_target_size
                && prev_sz != (w, h)
            {
                if let Some(slot) = self
                    .recent_host_sizes
                    .iter_mut()
                    .find(|(sz, _)| *sz == prev_sz)
                {
                    slot.1 = now;
                } else {
                    if self.recent_host_sizes.len() >= MAX_RECENT_HOST_SIZES {
                        self.recent_host_sizes.remove(0);
                    }
                    self.recent_host_sizes.push((prev_sz, now));
                }
            }
            self.host_target_size = Some(((w, h), now));
            // R2: defer child XResizeWindow until GPU/CPU present so the window never flashes old
            // pixels or exposed background strips ahead of the new frame.
            self.pending_win_resize = Some((w, h));
            self.pending_host_resize = true;
            self.deferred_parent_resize = None;
            return;
        }
        unsafe {
            (self.fns.resize_win)(self.dpy, self.win, w, h);
            (self.fns.flush)(self.dpy);
        }
        self.applied_win_size = (w, h);
    }
    fn refresh_dock_geometry(&mut self, output: Option<&str>) -> Vec<(i32, i32, u32, u32)> {
        if self.root_win != 0
            && let Some(ga) = self.fns.get_attrs
        {
            let mut rattrs: XWindowAttributes = unsafe { std::mem::zeroed() };
            if unsafe { ga(self.dpy, self.root_win, &mut rattrs) } != 0
                && rattrs.width > 0
                && rattrs.height > 0
            {
                self.dock_root_size = (rattrs.width as u32, rattrs.height as u32);
            }
        }
        let monitors = query_xrandr_monitors(self.dpy, self.root_win);
        let rects: Vec<(i32, i32, u32, u32)> = monitors.iter().map(|m| m.rect).collect();
        self.dock_monitor_rect = output
            .and_then(|name| monitors.iter().find(|m| m.name == name))
            .or_else(|| monitors.iter().find(|m| m.primary))
            .or_else(|| monitors.first())
            .map_or((0, 0, self.dock_root_size.0, self.dock_root_size.1), |m| {
                m.rect
            });
        rects
    }

    pub(super) fn is_dock_reserved(&self) -> bool {
        self.dock_reserved
    }
    pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        self.dock_options.as_ref().map(|d| d.edge)
    }
    pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
        if self.destroyed || self.disconnected {
            return None;
        }
        let (edge, thick, output) = {
            let opts = self.dock_options.as_mut()?;
            opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
            (opts.edge, opts.thickness_px, opts.output.clone())
        };
        let monitor_rects = self.refresh_dock_geometry(output.as_deref());
        let scale = self.scale_factor();
        let (px, py, pw, ph, struts) = if self.dock_reserved {
            match super::dock::x11_dock_geometry_and_strut(
                edge,
                thick,
                scale,
                self.dock_monitor_rect,
                &monitor_rects,
                self.dock_root_size,
                true,
            ) {
                Ok(((px, py, pw, ph), partial, legacy_strut)) => {
                    (px, py, pw, ph, Some((partial, legacy_strut)))
                }
                Err(_) => {
                    let (px, py, pw, ph) = super::dock::x11_fallback_dock_rect(
                        edge,
                        thick,
                        scale,
                        self.dock_monitor_rect,
                    );
                    (px, py, pw, ph, None)
                }
            }
        } else {
            let (px, py, pw, ph) =
                super::dock::x11_fallback_dock_rect(edge, thick, scale, self.dock_monitor_rect);
            (px, py, pw, ph, None)
        };
        if (pw, ph) != (self.cur_w, self.cur_h) {
            self.pending_dock_resize = Some((pw, ph));
            self.wake.wake();
        }
        (self.cur_w, self.cur_h) = (pw, ph);
        unsafe {
            if struts.is_none() {
                set_fallback_position_hints(
                    self.dpy,
                    self.win,
                    self.fns.set_wm_normal_hints,
                    (px, py, pw, ph),
                );
            }
            if let Some(mrw) = self.fns.move_resize_win {
                mrw(self.dpy, self.win, px, py, pw, ph);
            } else {
                (self.fns.resize_win)(self.dpy, self.win, pw, ph);
            }
            if let Some((partial, legacy_strut)) = struts {
                if let Some(cp) = self.fns.change_prop {
                    let p32 = partial.map(c_ulong::from);
                    if self.atom_strut_partial != 0 {
                        cp(
                            self.dpy,
                            self.win,
                            self.atom_strut_partial,
                            6,
                            32,
                            0,
                            p32.as_ptr().cast(),
                            12,
                        );
                    }
                    if self.atom_strut != 0 {
                        if let Some(strut) = legacy_strut {
                            let s32 = strut.map(c_ulong::from);
                            cp(
                                self.dpy,
                                self.win,
                                self.atom_strut,
                                6,
                                32,
                                0,
                                s32.as_ptr().cast(),
                                4,
                            );
                        } else if let Some(dp) = self.fns.delete_prop {
                            dp(self.dpy, self.win, self.atom_strut);
                        }
                    }
                }
            } else if self.dock_reserved
                && let Some(dp) = self.fns.delete_prop
            {
                if self.atom_strut_partial != 0 {
                    dp(self.dpy, self.win, self.atom_strut_partial);
                }
                if self.atom_strut != 0 {
                    dp(self.dpy, self.win, self.atom_strut);
                }
            }
            (self.fns.flush)(self.dpy);
            if let Some(s) = self.fns.sync {
                s(self.dpy, 0);
            }
        }
        Some((pw, ph))
    }
    pub(super) fn set_cursor(&mut self, c: NativeCursor) {
        if self.destroyed || self.disconnected {
            return;
        }
        if self.last_cursor == Some(c) {
            return;
        }
        self.last_cursor = Some(c);
        if self.cur_cursor != 0
            && let Some(fc) = self.fns.free_cursor
        {
            unsafe { fc(self.dpy, self.cur_cursor) };
            self.cur_cursor = 0;
        }
        let Some(shape) = x11_cursor_font_id(c) else {
            if let Some(uc) = self.fns.undefine_cursor {
                unsafe {
                    uc(self.dpy, self.win);
                    (self.fns.flush)(self.dpy);
                }
            }
            return;
        };
        if let (Some(cfc), Some(dc)) = (self.fns.create_font_cursor, self.fns.define_cursor) {
            let cid = unsafe { cfc(self.dpy, shape) };
            if cid != 0 {
                self.cur_cursor = cid;
                unsafe {
                    dc(self.dpy, self.win, cid);
                    (self.fns.flush)(self.dpy);
                }
            }
        }
    }
    pub(super) fn destroy(&mut self) {
        if self.display_closed {
            return;
        }
        let win_already_destroyed = self.destroyed;
        self.destroyed = true;
        self.display_closed = true;
        self.reset_input(ResetReason::Destroyed);
        if let (Some(session), Some(conn)) = (self.outbound_drag.take(), self.x11rb_conn.as_deref())
        {
            let _ = session.cancel(conn);
        }
        self.x11rb_conn = None;
        self.last_cursor = None;
        for slot in &mut self.shm_bufs {
            if let Some(shm) = slot.take() {
                shm.destroy(self.dpy, self.fns.flush, self.xcb.as_ref());
            }
        }
        if !self.xic.is_null() || !self.xim.is_null() {
            let _xim_guard = X11_XIM_LIFECYCLE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !self.xic.is_null() {
                if let Some(dic) = self.fns.destroy_ic {
                    unsafe { dic(self.xic) };
                }
                self.xic = null_mut();
            }
            if !self.xim.is_null() {
                if let Some(cim) = self.fns.close_im {
                    unsafe { cim(self.xim) };
                }
                self.xim = null_mut();
            }
        }
        if !self.ime_state.is_null() {
            unsafe {
                drop(Box::from_raw(self.ime_state));
            }
            self.ime_state = null_mut();
        }
        if self.cur_cursor != 0
            && let Some(fc) = self.fns.free_cursor
        {
            unsafe { fc(self.dpy, self.cur_cursor) };
            self.cur_cursor = 0;
        }
        self.uninstall_xdnd_proxy();
        self.flush();
        if self.xdnd_proxy_win != 0 {
            if let Some(xcb) = self.xcb.as_ref() {
                let _ = xcb.destroy_window_checked(self.xdnd_proxy_win as u32);
            } else {
                unsafe { (self.fns.destroy_win)(self.dpy, self.xdnd_proxy_win) };
            }
            self.xdnd_proxy_win = 0;
        }
        if self.dock_reserved && !win_already_destroyed {
            if let Some(xcb) = self.xcb.as_ref() {
                if self.atom_strut_partial != 0 {
                    let _ = xcb
                        .delete_property_checked(self.win as u32, self.atom_strut_partial as u32);
                }
                if self.atom_strut != 0 {
                    let _ = xcb.delete_property_checked(self.win as u32, self.atom_strut as u32);
                }
            } else if let Some(dp) = self.fns.delete_prop {
                if self.atom_strut_partial != 0 {
                    unsafe { dp(self.dpy, self.win, self.atom_strut_partial) };
                }
                if self.atom_strut != 0 {
                    unsafe { dp(self.dpy, self.win, self.atom_strut) };
                }
            }
        }
        if !win_already_destroyed {
            if let Some(xcb) = self.xcb.as_ref() {
                // Checked XCB destroy so destroying our child window after concurrent DAW parent
                // destruction swallows `BadWindow` cleanly instead of triggering Xlib `exit(1)`.
                let _ = xcb.destroy_window_checked(self.win as u32);
            } else if self.parent == 0 {
                unsafe { (self.fns.destroy_win)(self.dpy, self.win) };
            }
        }
        if self.colormap != 0
            && let Some(fc) = self.fns.free_cmap
        {
            unsafe { fc(self.dpy, self.colormap) };
            self.colormap = 0;
        }
        unsafe {
            (self.fns.free_gc)(self.dpy, self.gc);
        }
        self.display = None;
    }
}

impl Drop for X11Window {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Maps [`NativeCursor`] to an X11 `cursorfont.h` glyph ID (`None` resets to parent cursor).
/// `NwseResize` = `XC_top_left_corner` (`134`), `NeswResize` = `XC_top_right_corner` (`136`).
pub(super) const fn x11_cursor_font_id(c: NativeCursor) -> Option<c_uint> {
    match c {
        NativeCursor::Default => None,
        NativeCursor::Pointer => Some(60),
        NativeCursor::Text => Some(152),
        NativeCursor::Grab | NativeCursor::Grabbing | NativeCursor::Move => Some(52),
        NativeCursor::EwResize => Some(108),
        NativeCursor::NsResize => Some(116),
        NativeCursor::NwseResize => Some(134),
        NativeCursor::NeswResize => Some(136),
        NativeCursor::Crosshair => Some(34),
        NativeCursor::NotAllowed => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_diagonal_resize_cursors_match_cursorfont_h() {
        assert_eq!(x11_cursor_font_id(NativeCursor::Default), None);
        assert_eq!(x11_cursor_font_id(NativeCursor::EwResize), Some(108));
        assert_eq!(x11_cursor_font_id(NativeCursor::NsResize), Some(116));
        assert_eq!(
            x11_cursor_font_id(NativeCursor::NwseResize),
            Some(134),
            "XC_top_left_corner is 134"
        );
        assert_eq!(
            x11_cursor_font_id(NativeCursor::NeswResize),
            Some(136),
            "XC_top_right_corner is 136"
        );
    }

    #[test]
    fn x11_clipboard_type_checking_and_decoding() {
        let atoms = X11ClipboardAtoms {
            utf8_string: 100,
            string: 31,
            text_plain_utf8: 101,
            incr: 102,
        };
        assert_eq!(
            decode_x11_clipboard_bytes(100, 8, "Hello \u{1F3B5}".as_bytes(), atoms),
            ClipboardReadResult::Ready(Some("Hello \u{1F3B5}".into()))
        );
        assert_eq!(
            decode_x11_clipboard_bytes(101, 8, b"text/plain utf8", atoms),
            ClipboardReadResult::Ready(Some("text/plain utf8".into()))
        );
        assert_eq!(
            decode_x11_clipboard_bytes(31, 8, b"Caf\xe9", atoms),
            ClipboardReadResult::Ready(Some("Caf\u{00E9}".into()))
        );
        assert_eq!(
            decode_x11_clipboard_bytes(100, 8, &[0xFF, 0xFE, 0x80], atoms),
            ClipboardReadResult::Failed,
            "invalid UTF-8 must report ClipboardReadResult::Failed, not empty Ready(None)"
        );
        assert_eq!(
            decode_x11_clipboard_bytes(200, 8, b"\x89PNG\r\n", atoms),
            ClipboardReadResult::Ready(None),
            "image/png MIME type must be treated as non-text empty"
        );
        assert_eq!(
            decode_x11_clipboard_bytes(100, 32, b"abcd", atoms),
            ClipboardReadResult::Ready(None),
            "non-8-bit format must be rejected"
        );
    }

    #[test]
    fn x11_clipboard_incr_chunk_assembly() {
        let atoms = X11ClipboardAtoms {
            utf8_string: 100,
            string: 31,
            text_plain_utf8: 101,
            incr: 102,
        };
        let mut incr = IncrAssembler::new(atoms);
        assert_eq!(
            incr.push_chunk(100, 8, &[b'H', b'i', b' ', 0xF0, 0x9F]),
            Ok(true)
        );
        assert_eq!(incr.push_chunk(100, 8, &[0x8E, 0xB5]), Ok(true));
        assert_eq!(incr.push_chunk(100, 8, &[]), Ok(false));
        assert_eq!(
            incr.finish(),
            ClipboardReadResult::Ready(Some("Hi \u{1F3B5}".into()))
        );

        let mut bad_mime = IncrAssembler::new(atoms);
        assert_eq!(bad_mime.push_chunk(999, 8, b"PNGDATA"), Err(()));

        let mut too_big = IncrAssembler::new(atoms);
        let half = vec![b'a'; 600 * 1024];
        assert_eq!(too_big.push_chunk(100, 8, &half), Ok(true));
        assert_eq!(
            too_big.push_chunk(100, 8, &half),
            Err(()),
            "INCR > 1 MiB must be rejected"
        );
    }

    #[test]
    fn x11_clipboard_image_targets_and_incr_state_machine() {
        use morf_core::{ClipboardImage, ClipboardImageOutcome};

        let atoms = X11ClipboardImageAtoms {
            image_png: 500,
            targets: 501,
            atom: 4,
            incr: 502,
        };

        // 1. TARGETS parsing validates ATOM/TARGETS type, 32-bit format, and alignment.
        let mut raw_targets = Vec::new();
        for a in [501u32, 100u32, 500u32] {
            raw_targets.extend_from_slice(&a.to_ne_bytes());
        }
        assert_eq!(
            parse_x11_targets(4, 32, &raw_targets, atoms),
            Some(vec![501, 100, 500])
        );
        assert_eq!(
            parse_x11_targets(501, 32, &raw_targets, atoms),
            Some(vec![501, 100, 500])
        );
        assert_eq!(parse_x11_targets(4, 8, &raw_targets, atoms), None);
        assert_eq!(parse_x11_targets(999, 32, &raw_targets, atoms), None);
        assert_eq!(parse_x11_targets(4, 32, &[1, 2, 3], atoms), None);

        // 2. INCR multi-chunk binary PNG assembly succeeds with non-UTF-8 bytes.
        let mut incr = ImageIncrAssembler::new(500, 1024);
        assert!(incr.check_size_hint(512).is_ok());
        assert_eq!(
            incr.check_size_hint(1025),
            Err(ClipboardImageOutcome::Oversized { limit_bytes: 1024 })
        );
        assert_eq!(incr.push_chunk(500, 8, &[0x89, b'P', b'N', b'G']), Ok(true));
        assert_eq!(incr.push_chunk(500, 8, &[0xFF, 0xFE, 0x00, 0x01]), Ok(true));
        assert_eq!(incr.push_chunk(500, 8, &[]), Ok(false));
        assert_eq!(
            incr.finish(),
            ClipboardImageOutcome::Image(ClipboardImage::Png(vec![
                0x89, b'P', b'N', b'G', 0xFF, 0xFE, 0x00, 0x01
            ]))
        );

        // 3. Oversized chunk returns Oversized with configured limit.
        let mut capped = ImageIncrAssembler::new(500, 6);
        assert_eq!(capped.push_chunk(500, 8, &[1, 2, 3, 4]), Ok(true));
        assert_eq!(
            capped.push_chunk(500, 8, &[5, 6, 7]),
            Err(ClipboardImageOutcome::Oversized { limit_bytes: 6 })
        );

        // 4. Wrong type -> Unsupported; non-8-bit format -> Failed; empty EOF -> Empty.
        let mut wrong_ty = ImageIncrAssembler::new(500, 64);
        assert_eq!(
            wrong_ty.push_chunk(999, 8, b"hello"),
            Err(ClipboardImageOutcome::Unsupported)
        );
        let mut wrong_fmt = ImageIncrAssembler::new(500, 64);
        assert!(matches!(
            wrong_fmt.push_chunk(500, 32, &[0, 0, 0, 1]),
            Err(ClipboardImageOutcome::Failed(_))
        ));
        let empty = ImageIncrAssembler::new(500, 64);
        assert_eq!(empty.finish(), ClipboardImageOutcome::Empty);

        // 5. Missing property (type=0, fmt=0, len=0), wrong-type empty chunk, or wrong-format
        //    empty chunk after partial data must NEVER be accepted as clean INCR EOF.
        let mut missing_eof = ImageIncrAssembler::new(500, 64);
        assert_eq!(missing_eof.push_chunk(500, 8, &[0x89, b'P']), Ok(true));
        assert!(matches!(
            missing_eof.push_chunk(0, 0, &[]),
            Err(ClipboardImageOutcome::Failed(_))
        ));

        let mut wrong_ty_eof = ImageIncrAssembler::new(500, 64);
        assert_eq!(wrong_ty_eof.push_chunk(500, 8, &[0x89, b'P']), Ok(true));
        assert!(matches!(
            wrong_ty_eof.push_chunk(999, 8, &[]),
            Err(ClipboardImageOutcome::Failed(_))
        ));

        let mut wrong_fmt_eof = ImageIncrAssembler::new(500, 64);
        assert_eq!(wrong_fmt_eof.push_chunk(500, 8, &[0x89, b'P']), Ok(true));
        assert!(matches!(
            wrong_fmt_eof.push_chunk(500, 32, &[]),
            Err(ClipboardImageOutcome::Failed(_))
        ));
    }

    #[test]
    fn x11_utf8_and_latin1_key_decoding_and_ime_preedit() {
        assert_eq!(decode_x11_key_bytes("café 日本".as_bytes()), "café 日本");
        assert_eq!(
            decode_x11_key_bytes(&[0xE9]),
            "é",
            "Latin-1 fallback must not drop accented chars"
        );
        assert_eq!(
            decode_x11_key_bytes(b"\x03a\x1B"),
            "a",
            "control bytes stripped"
        );

        let mut ime = X11ImeState::new();
        ime.apply_draw(0, 0, Some("に"));
        ime.apply_draw(1, 0, Some("ほ"));
        ime.apply_draw(0, 2, Some("日本"));
        ime.clear();
        assert_eq!(
            ime.events,
            vec![
                NativeImeEvent::Preedit("に".into()),
                NativeImeEvent::Preedit("にほ".into()),
                NativeImeEvent::Preedit("日本".into()),
                NativeImeEvent::Clear,
            ]
        );
    }

    #[test]
    fn xim_preedit_draw_handles_multibyte_utf8_and_wchar_and_constants_match_xlib() {
        // Matches /usr/include/X11/Xlib.h: XIMPreeditCallbacks=0x0002L, XIMStatusNone=0x0800L.
        assert_eq!(XIM_PREEDIT_CALLBACKS, 0x0002);
        assert_eq!(XIM_STATUS_NOTHING, 0x0400);
        assert_eq!(XIM_STATUS_NONE, 0x0800);

        let mut ime = X11ImeState::new();
        let client = (&mut ime as *mut X11ImeState).cast::<c_void>();

        // 1. Multibyte UTF-8: "日本" has length = 2 characters, 6 UTF-8 bytes + NUL.
        let mut mb = b"\xE6\x97\xA5\xE6\x9C\xAC\0".to_vec();
        let mut mb_text = XimText {
            length: 2,
            feedback: null_mut(),
            encoding_is_wchar: 0,
            string: mb.as_mut_ptr().cast::<c_char>(),
        };
        let mut mb_draw = XimPreeditDrawCallbackStruct {
            caret: 2,
            chg_first: 0,
            chg_length: 0,
            text: &mut mb_text,
        };
        unsafe {
            xim_preedit_draw(
                null_mut(),
                client,
                (&mut mb_draw as *mut XimPreeditDrawCallbackStruct).cast(),
            )
        };

        // 2. Wide-char (`encoding_is_wchar = 1`): replace 2 chars with "日本語" (3 u32 codepoints).
        let mut wc: Vec<u32> = vec!['日' as u32, '本' as u32, '語' as u32];
        let mut wc_text = XimText {
            length: 3,
            feedback: null_mut(),
            encoding_is_wchar: 1,
            string: wc.as_mut_ptr().cast::<c_char>(),
        };
        let mut wc_draw = XimPreeditDrawCallbackStruct {
            caret: 3,
            chg_first: 0,
            chg_length: 2,
            text: &mut wc_text,
        };
        unsafe {
            xim_preedit_draw(
                null_mut(),
                client,
                (&mut wc_draw as *mut XimPreeditDrawCallbackStruct).cast(),
            )
        };
        unsafe { xim_preedit_done(null_mut(), client, null_mut()) };

        assert_eq!(
            ime.events,
            vec![
                NativeImeEvent::Preedit("日本".into()),
                NativeImeEvent::Preedit("日本語".into()),
                NativeImeEvent::Clear,
            ]
        );
    }

    #[test]
    fn x11_mit_shm_stride_guard_rejects_padded_or_non_32bpp_images() {
        assert_eq!(
            shm_image_matches_packed_rgba32(32, 64 * 4, 48, 64, 48),
            Some(64 * 4 * 48)
        );
        assert_eq!(
            shm_image_matches_packed_rgba32(32, 64 * 4 + 16, 48, 64, 48),
            None,
            "padded stride must fall back"
        );
        assert_eq!(
            shm_image_matches_packed_rgba32(24, 64 * 4, 48, 64, 48),
            None,
            "non-32bpp must fall back"
        );
        assert_eq!(
            shm_image_matches_packed_rgba32(32, 64 * 4, 40, 64, 48),
            None,
            "height mismatch must fall back"
        );
    }

    #[test]
    fn x11_backdrop_cap_requires_advertised_blur_property_for_frosted() {
        assert_eq!(x11_backdrop_cap(false, false), crate::Backdrop::Opaque);
        assert_eq!(x11_backdrop_cap(false, true), crate::Backdrop::Opaque);
        assert_eq!(x11_backdrop_cap(true, false), crate::Backdrop::Translucent);
        assert_eq!(x11_backdrop_cap(true, true), crate::Backdrop::Frosted);
    }

    #[test]
    fn x11_mod_tracker_computes_post_event_mods_and_tracks_left_right_chords() {
        let mut tracker = X11ModTracker::default();
        let none = NativeMods::default();
        let ctrl = NativeMods { ctrl: true, ..none };
        let shift = NativeMods {
            shift: true,
            ..none
        };
        let shift_alt = NativeMods {
            shift: true,
            alt: true,
            ..none
        };
        let alt = NativeMods { alt: true, ..none };
        let meta = NativeMods { meta: true, ..none };

        // Simple Control_L press/release (XKeyEvent.state is pre-event).
        assert_eq!(tracker.on_key(none, 0xFFE3, true), ctrl);
        assert_eq!(tracker.on_key(ctrl, 0xFFE3, false), none);

        // Left + Right Control held simultaneously: releasing Control_L keeps ctrl=true until Control_R releases.
        assert_eq!(tracker.on_key(none, 0xFFE3, true), ctrl);
        assert_eq!(tracker.on_key(ctrl, 0xFFE4, true), ctrl);
        assert_eq!(tracker.on_key(ctrl, 0xFFE3, false), ctrl);
        assert_eq!(tracker.on_key(ctrl, 0xFFE4, false), none);

        // Shift_L press -> Alt_L press (arrives as XK_Meta_L 0xFFE7 under Shift) -> Shift_L up -> Alt_L up (0xFFE9).
        assert_eq!(tracker.on_key(none, 0xFFE1, true), shift);
        assert_eq!(tracker.on_key(shift, 0xFFE7, true), shift_alt);
        assert_eq!(tracker.on_key(shift_alt, 0xFFE1, false), alt);
        assert_eq!(tracker.on_key(alt, 0xFFE9, false), none);

        // Dedicated Super_L press/release maps to meta.
        assert_eq!(tracker.on_key(none, 0xFFEB, true), meta);
        assert_eq!(tracker.on_key(meta, 0xFFEB, false), none);

        // Focus loss clears held bits; releasing a pre-focus modifier clears cleanly instead of sticking.
        assert_eq!(tracker.on_key(none, 0xFFE3, true), ctrl);
        tracker.clear();
        assert_eq!(tracker.on_key(ctrl, 0xFFE3, false), none);

        // Pointer reconcile clears stale bits if X11 reports the group is no longer active.
        assert_eq!(tracker.on_key(none, 0xFFE3, true), ctrl);
        assert_eq!(tracker.on_key(ctrl, 0xFFE4, true), ctrl);
        tracker.reconcile(none);
        assert_eq!(tracker.on_key(ctrl, 0xFFE3, false), none);
    }

    #[test]
    fn deferred_resize_expires_without_socket_activity() {
        let now = std::time::Instant::now();
        let remaining = |elapsed| resize_echo_remaining(now + elapsed, Some(now), Some(now));
        assert_eq!(remaining(std::time::Duration::ZERO), 300);
        assert_eq!(remaining(std::time::Duration::from_micros(299_999)), 1);
        assert_eq!(remaining(HOST_RESIZE_ECHO_WINDOW), 0);
        assert_eq!(resize_echo_remaining(now, Some(now), None), 0);
        if std::env::var_os("DISPLAY").is_some() {
            let mut win = X11Window::open_with_options(
                0,
                64,
                64,
                &super::super::WindowOpenOptions::default(),
            )
            .unwrap();
            win.deferred_parent_resize = Some((80, 80));
            win.recent_host_sizes.push(((80, 80), now));
            win.host_target_size = Some(((90, 90), now));
            assert_eq!(win.resize_timeout(now), Some(300));
            win.prune_host_resize_echo(now + HOST_RESIZE_ECHO_WINDOW);
            assert!(win.recent_host_sizes.is_empty());
            assert!(win.wait_events_timeout(Some(0)));
        }
    }

    #[test]
    fn x11_top_level_scale_state_honors_host_override() {
        let mut top = ScaleState::new(1.0);
        assert_eq!(top.on_os_scale(1.5, 1e-4), Some(1.5));
        assert_eq!((top.os(), top.effective()), (1.5, 1.5));

        // Explicit host_override = Some(1.0) records os_dpi without overwriting effective scale.
        assert_eq!(top.set_host_override(Some(1.0)), 1.0);
        assert_eq!(top.on_os_scale(2.0, 1e-4), None);
        assert_eq!((top.os(), top.effective()), (2.0, 1.0));
        assert_eq!(top.set_host_override(None), 2.0);
    }

    #[test]
    fn x11_window_set_cursor_caches_last_cursor_and_presents_via_mit_shm_and_fallback() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let Ok(mut win) =
            X11Window::open_with_options(0, 64, 64, &super::super::WindowOpenOptions::default())
        else {
            return;
        };
        win.set_cursor(NativeCursor::Pointer);
        let first_id = win.cur_cursor;
        assert_ne!(
            first_id, 0,
            "XCreateFontCursor should allocate a non-zero cursor handle"
        );
        win.set_cursor(NativeCursor::Pointer);
        assert_eq!(
            win.cur_cursor, first_id,
            "unchanged cursor must reuse existing X11 cursor without recreating it"
        );
        win.set_cursor(NativeCursor::Default);
        assert_eq!(
            win.cur_cursor, 0,
            "Default cursor should undefine custom cursor"
        );

        let frame = vec![0x80u8; 64 * 64 * 4];
        win.present_rgba8(64, 64, &frame)
            .expect("MIT-SHM or PutImage present must succeed");
        if win.shm_fns.is_some() && !win.shm_disabled {
            assert!(
                win.uses_mit_shm(),
                "Xvfb with MIT-SHM must use XShm fast path"
            );
        }
        // Force fallback to XPutImage and verify it also succeeds seamlessly.
        win.shm_disabled = true;
        win.present_rgba8(64, 64, &frame)
            .expect("PutImage fallback must succeed");
        win.destroy();
    }

    #[test]
    fn x11_xcb_wire_event_encoders_match_x11rb_canonical_wire_format() {
        use x11rb::protocol::xproto::{
            ClientMessageData, ClientMessageEvent, KeyPressEvent, KeyReleaseEvent,
            SelectionNotifyEvent,
        };
        use x11rb::x11_utils::Serialize;

        let sn = SelectionNotifyEvent {
            response_type: 31,
            sequence: 0,
            time: 0x1234_5678,
            requestor: 0x0040_0001,
            selection: 317,
            target: 318,
            property: 319,
        };
        let sn_wire = encode_xcb_selection_notify(0x1234_5678, 0x0040_0001, 317, 318, 319);
        assert_eq!(
            &sn_wire[..24],
            &sn.serialize()[..],
            "SelectionNotify wire bytes must match x11rb canonical serialization"
        );
        assert_eq!(
            &sn_wire[24..],
            &[0u8; 8],
            "SelectionNotify trailing pad must be zero"
        );

        let cm = ClientMessageEvent {
            response_type: 33,
            format: 32,
            sequence: 0,
            window: 0x0020_0005,
            type_: 401,
            data: ClientMessageData::from([1, 2, 3, 4, 5]),
        };
        assert_eq!(
            encode_xcb_client_message_32(0x0020_0005, 401, [1, 2, 3, 4, 5]),
            cm.serialize(),
            "ClientMessage(32) wire bytes must match x11rb canonical serialization"
        );

        let kp = KeyPressEvent {
            response_type: 2,
            detail: 38,
            sequence: 0,
            time: 0x0102_0304,
            root: 0x0000_0100,
            event: 0x0020_0009,
            child: 0,
            root_x: 120,
            root_y: -45,
            event_x: 10,
            event_y: 20,
            state: x11rb::protocol::xproto::KeyButMask::from(5u16),
            same_screen: true,
        };
        assert_eq!(
            encode_xcb_key_event(
                true,
                38,
                0x0102_0304,
                0x0000_0100,
                0x0020_0009,
                0,
                120,
                -45,
                10,
                20,
                5,
                true
            ),
            kp.serialize(),
            "KeyPress wire bytes must match x11rb canonical serialization"
        );

        let kr = KeyReleaseEvent {
            response_type: 3,
            detail: 65,
            sequence: 0,
            time: 99,
            root: 1,
            event: 2,
            child: 0,
            root_x: 0,
            root_y: 0,
            event_x: 0,
            event_y: 0,
            state: x11rb::protocol::xproto::KeyButMask::from(0u16),
            same_screen: true,
        };
        assert_eq!(
            encode_xcb_key_event(false, 65, 99, 1, 2, 0, 0, 0, 0, 0, 0, true),
            kr.serialize(),
            "KeyRelease wire bytes must match x11rb canonical serialization"
        );
    }

    #[test]
    fn x11_checked_xcb_absorbs_bad_window_errors_without_xseterrorhandler() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let Ok(mut win) =
            X11Window::open_with_options(0, 64, 64, &super::super::WindowOpenOptions::default())
        else {
            return;
        };
        let xcb = win
            .xcb
            .as_ref()
            .expect("libX11-xcb / libxcb must load on live X11 display");
        // Bogus XID triggers BadWindow from the X server; checked XCB absorbs it per-cookie
        // without touching process-global XSetErrorHandler or terminating the process.
        let bogus_win = 0x07FF_FFFE_u32;
        assert!(
            !xcb.set_input_focus_checked(2, bogus_win, 0),
            "checked SetInputFocus on nonexistent window must return false instead of crashing"
        );
        let wire = encode_xcb_client_message_32(bogus_win, 4, [0; 5]);
        assert!(
            !xcb.send_event_checked(false, bogus_win, 0, &wire),
            "checked SendEvent on nonexistent window must return false instead of crashing"
        );
        assert!(
            xcb.get_property_u32_vec(bogus_win, 4, 4, 16).is_none(),
            "checked GetProperty on nonexistent window must return None instead of crashing"
        );
        assert!(
            !xcb.select_input_checked(bogus_win, 0x0002_0000),
            "checked ChangeWindowAttributes(EVENT_MASK) on nonexistent window must return false instead of crashing"
        );
        win.destroy();
    }

    #[test]
    fn x11_want_argb32_never_forces_32bit_visual_on_opaque_windows() {
        // Opaque top-level window MUST stay on the screen default visual even with a compositor.
        assert!(!x11_want_argb32(0, false, false));
        assert!(!x11_want_argb32(0, false, true));
        // Embedded child windows (parent != 0) never request top-level ARGB32 visuals.
        assert!(!x11_want_argb32(42, false, false));
        assert!(!x11_want_argb32(42, false, true));
        assert!(!x11_want_argb32(42, true, false));
        assert!(!x11_want_argb32(42, true, true));
        // Translucent top-level window requests ARGB32 only when a compositor is active.
        assert!(!x11_want_argb32(0, true, false));
        assert!(x11_want_argb32(0, true, true));
    }

    #[test]
    fn x11_window_attributes_layout_matches_lp64_xlib_abi() {
        assert_eq!(std::mem::offset_of!(XWindowAttributes, x), 0);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, y), 4);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, width), 8);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, height), 12);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, border_width), 16);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, depth), 20);
        assert_eq!(std::mem::offset_of!(XWindowAttributes, visual), 24);
        assert!(std::mem::size_of::<XWindowAttributes>() >= 136);
        assert_eq!(std::mem::align_of::<XWindowAttributes>(), 8);
        assert_eq!(X11_CREATE_WINDOW_ATTR_MASK, 0x201A);
    }

    #[test]
    fn x11_embedded_visual_policy_inherits_24_or_32_and_overrides_other_depths() {
        let mut fake_visual_slot: u64 = 0;
        let fake_visual: Ptr = (&mut fake_visual_slot as *mut u64).cast();

        assert_eq!(
            select_embedded_visual_policy(Some((24, fake_visual))),
            EmbeddedVisualPolicy::InheritParent {
                depth: 24,
                visual: fake_visual,
            }
        );
        assert_eq!(
            select_embedded_visual_policy(Some((32, fake_visual))),
            EmbeddedVisualPolicy::InheritParent {
                depth: 32,
                visual: fake_visual,
            }
        );
        assert_eq!(
            select_embedded_visual_policy(Some((16, fake_visual))),
            EmbeddedVisualPolicy::Explicit24BitTrueColor
        );
        assert_eq!(
            select_embedded_visual_policy(Some((24, null_mut()))),
            EmbeddedVisualPolicy::Explicit24BitTrueColor
        );
        assert_eq!(
            select_embedded_visual_policy(None),
            EmbeddedVisualPolicy::DefaultSimple
        );
    }

    #[test]
    fn x11_client_message_classifies_wm_delete_wm_take_focus_and_xembed() {
        const WM_PROTOCOLS: c_ulong = 100;
        const WM_DELETE: c_ulong = 101;
        const WM_TAKE_FOCUS: c_ulong = 102;
        const XEMBED: c_ulong = 200;

        assert_eq!(
            classify_x11_client_message(
                32,
                WM_PROTOCOLS,
                &[WM_DELETE as c_long, 0, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::CloseRequested
        );
        assert_eq!(
            classify_x11_client_message(
                32,
                WM_PROTOCOLS,
                &[WM_TAKE_FOCUS as c_long, 0x1234_5678, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::TakeFocus {
                timestamp: 0x1234_5678,
            }
        );
        assert_eq!(
            classify_x11_client_message(
                32,
                XEMBED,
                &[9001, XEMBED_FOCUS_IN, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::FocusChanged {
                focused: true,
                timestamp: 9001,
            }
        );
        // XEMBED_WINDOW_ACTIVATE must NOT emit FocusChanged(true) (host top-level activation
        // does not grant keyboard focus to the embedded client).
        assert_eq!(
            classify_x11_client_message(
                32,
                XEMBED,
                &[9001, XEMBED_WINDOW_ACTIVATE, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::Ignore
        );
        for opcode in [XEMBED_WINDOW_DEACTIVATE, XEMBED_FOCUS_OUT] {
            assert_eq!(
                classify_x11_client_message(
                    32,
                    XEMBED,
                    &[9002, opcode, 0, 0, 0],
                    WM_PROTOCOLS,
                    WM_DELETE,
                    WM_TAKE_FOCUS,
                    XEMBED,
                ),
                X11ClientMessageAction::FocusChanged {
                    focused: false,
                    timestamp: 9002,
                }
            );
        }
        // Non-32-bit ClientMessage format, unknown XEmbed opcode, and zero atoms are ignored.
        assert_eq!(
            classify_x11_client_message(
                8,
                WM_PROTOCOLS,
                &[WM_DELETE as c_long, 0, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::Ignore
        );
        assert_eq!(
            classify_x11_client_message(
                16,
                XEMBED,
                &[9001, XEMBED_FOCUS_IN, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::Ignore
        );
        assert_eq!(
            classify_x11_client_message(
                32,
                XEMBED,
                &[0, 99, 0, 0, 0],
                WM_PROTOCOLS,
                WM_DELETE,
                WM_TAKE_FOCUS,
                XEMBED,
            ),
            X11ClientMessageAction::Ignore
        );
        assert_eq!(
            classify_x11_client_message(32, 0, &[0; 5], 0, 0, 0, 0),
            X11ClientMessageAction::Ignore
        );
    }

    #[test]
    fn x11_xlib_focus_fallback_handles_missing_xcb_without_crashing() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let Ok(mut win) =
            X11Window::open_with_options(0, 64, 64, &super::super::WindowOpenOptions::default())
        else {
            return;
        };
        assert_ne!(
            win.atom_wm_take_focus, 0,
            "WM_TAKE_FOCUS atom must be interned on live X11 display"
        );
        assert_ne!(
            win.atom_xembed, 0,
            "_XEMBED atom must be interned on live X11 display"
        );
        // Simulate missing libX11-xcb.so.1 and exercise the Xlib XSetInputFocus fallback
        // on both the live window and a bogus XID (must trap BadWindow without aborting).
        win.xcb = None;
        win.set_keyboard_focus(true);
        win.set_input_focus_window(0x07FF_FFFE, 0);
        win.destroy();
    }

    #[test]
    fn x11_auto_repeat_pair_detection_requires_matching_window_keycode_and_time() {
        fn make_key_event(
            ev_type: c_int,
            window: c_ulong,
            keycode: c_uint,
            time: c_ulong,
        ) -> XEventBuf {
            let mut buf = XEventBuf([0; 48]);
            // SAFETY: `XEventBuf` has `XEvent` alignment and size >= `size_of::<XKeyEvent>()`.
            let kev = unsafe { &mut *(&mut buf as *mut XEventBuf).cast::<XKeyEvent>() };
            kev.ev_type = ev_type;
            kev.window = window;
            kev.keycode = keycode;
            kev.time = time;
            buf
        }

        let rel_buf = make_key_event(3, 42, 38, 12345);
        // SAFETY: initialized as `XKeyEvent` above.
        let rel = unsafe { &*(&rel_buf as *const XEventBuf).cast::<XKeyEvent>() };

        let matching_press = make_key_event(2, 42, 38, 12345);
        assert!(
            X11Window::is_auto_repeat_pair(rel, &matching_press, 42),
            "identical window/keycode/time KeyPress after KeyRelease is X11 auto-repeat"
        );
        assert!(
            !X11Window::is_auto_repeat_pair(rel, &make_key_event(2, 42, 38, 12346), 42),
            "different server timestamp is not auto-repeat"
        );
        assert!(
            !X11Window::is_auto_repeat_pair(rel, &make_key_event(2, 42, 39, 12345), 42),
            "different keycode is not auto-repeat"
        );
        assert!(
            !X11Window::is_auto_repeat_pair(rel, &make_key_event(2, 99, 38, 12345), 42),
            "different window is not auto-repeat"
        );
        assert!(
            !X11Window::is_auto_repeat_pair(rel, &make_key_event(3, 42, 38, 12345), 42),
            "non-KeyPress next event is not auto-repeat"
        );
    }

    #[test]
    fn x11_hosted_keygate_repeat_ownership_and_focus_loss_clear() {
        let mut gate = crate::keys::KeyGate::new_hosted();
        let none = NativeMods::default();
        // Hosted window before any claims: unclaimed key passes to host.
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Space, " ", none, true, false)
                .0
        );
        // Even if text field takes focus mid-hold, repeat stays with the host.
        gate.set(
            &crate::KeyClaims {
                field: crate::FieldClaim::Text,
                ..crate::KeyClaims::default()
            },
            true,
        );
        assert!(
            !gate
                .admit_and_resolve_key(None, NativeKey::Space, " ", none, true, true)
                .0,
            "auto-repeat must preserve host ownership mid-hold"
        );
        // Focus loss clears held keys so next fresh press evaluates live claims cleanly.
        gate.clear_held();
        assert!(
            gate.admit_and_resolve_key(None, NativeKey::Space, " ", none, true, false)
                .0,
            "fresh press after focus-loss clear_held must use current claims"
        );
        assert!(
            gate.admit_and_resolve_key(None, NativeKey::Space, "", none, false, false)
                .0
        );
    }

    #[test]
    fn x11_focus_event_filters_notify_pointer_and_pointer_root() {
        // Real keyboard focus transitions (NotifyAncestor..=NotifyNonlinearVirtual, NotifyDetailNone).
        for detail in [0, 1, 2, 3, 4, 7] {
            assert!(
                x11_is_real_focus_event(detail),
                "detail {detail} is a real keyboard focus transition"
            );
        }
        // Pseudo-focus notifications that fire when the pointer window observes ancestor/root transitions.
        assert!(!x11_is_real_focus_event(5), "NotifyPointer must be ignored");
        assert!(
            !x11_is_real_focus_event(6),
            "NotifyPointerRoot must be ignored"
        );
        // Verify Xlib ABI layout for XFocusChangeEvent fields after XAnyEvent.
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::offset_of!(XFocusChangeEvent, mode), 40);
            assert_eq!(std::mem::offset_of!(XFocusChangeEvent, detail), 44);
        }
    }

    #[test]
    fn x11_key_roundtrips_function_paging_and_insert_keys() {
        let keys = [
            NativeKey::PageUp,
            NativeKey::PageDown,
            NativeKey::Insert,
            NativeKey::F(1),
            NativeKey::F(2),
            NativeKey::F(3),
            NativeKey::F(4),
            NativeKey::F(5),
            NativeKey::F(6),
            NativeKey::F(7),
            NativeKey::F(8),
            NativeKey::F(9),
            NativeKey::F(10),
            NativeKey::F(11),
            NativeKey::F(12),
        ];
        for k in keys {
            let ks = x11_key_to_keysym(k);
            assert_ne!(ks, 0, "keysym for {k:?}");
            assert_eq!(x11_keysym(ks, ""), k, "roundtrip for {k:?}");
        }
    }

    #[test]
    fn x11_standalone_visual_policy_xembed_focus_wire_and_event_abi() {
        // Standalone visual policy picks explicit 24-bit TrueColor on 30-bit / non-24/32 roots.
        assert_eq!(
            select_standalone_visual_policy(false, 24),
            StandaloneVisualPolicy::InheritRoot
        );
        assert_eq!(
            select_standalone_visual_policy(false, 32),
            StandaloneVisualPolicy::InheritRoot
        );
        assert_eq!(
            select_standalone_visual_policy(false, 30),
            StandaloneVisualPolicy::Explicit24BitTrueColor
        );
        assert_eq!(
            select_standalone_visual_policy(false, 16),
            StandaloneVisualPolicy::Explicit24BitTrueColor
        );
        assert_eq!(
            select_standalone_visual_policy(true, 30),
            StandaloneVisualPolicy::WantArgb32
        );

        // XEMBED_REQUEST_FOCUS (opcode 3) wire encoding matches x11rb canonical format-32 ClientMessage.
        use x11rb::protocol::xproto::{ClientMessageData, ClientMessageEvent};
        use x11rb::x11_utils::Serialize;
        let expected = ClientMessageEvent {
            response_type: 33,
            format: 32,
            sequence: 0,
            window: 0x0040_0007,
            type_: 412,
            data: ClientMessageData::from([0x1234_5678u32, 3, 0, 0, 0]),
        };
        assert_eq!(
            encode_xembed_request_focus(0x0040_0007, 412, 0x1234_5678),
            expected.serialize()
        );

        // Verify LP64 Xlib ABI offsets for DestroyNotify, UnmapNotify, and ReparentNotify.
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::offset_of!(XDestroyWindowEvent, event), 32);
            assert_eq!(std::mem::offset_of!(XDestroyWindowEvent, window), 40);
            assert_eq!(std::mem::offset_of!(XUnmapEvent, event), 32);
            assert_eq!(std::mem::offset_of!(XUnmapEvent, window), 40);
            assert_eq!(std::mem::offset_of!(XReparentEvent, event), 32);
            assert_eq!(std::mem::offset_of!(XReparentEvent, window), 40);
            assert_eq!(std::mem::offset_of!(XReparentEvent, parent), 48);
        }
    }

    #[test]
    fn x11_embedded_lifecycle_unmap_reparent_destroy_and_xembed_focus_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, WindowClass,
        };
        let (host, screen_num) =
            x11rb::rust_connection::RustConnection::connect(None).expect("connect to X11 DISPLAY");
        let screen = &host.setup().roots[screen_num];
        let parent_a = host.generate_id().expect("xid parent_a");
        let parent_b = host.generate_id().expect("xid parent_b");
        let aux = CreateWindowAux::new()
            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY);
        host.create_window(
            screen.root_depth,
            parent_a,
            screen.root,
            0,
            0,
            200,
            150,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &aux,
        )
        .expect("create parent_a");
        host.create_window(
            screen.root_depth,
            parent_b,
            screen.root,
            0,
            0,
            240,
            180,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &aux,
        )
        .expect("create parent_b");
        host.map_window(parent_a).expect("map parent_a");
        host.map_window(parent_b).expect("map parent_b");
        host.flush().expect("flush parents");

        let mut win = X11Window::open_with_options(
            parent_a,
            200,
            150,
            &super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded X11Window");
        let mut evs = Vec::new();
        win.poll_events(&mut evs);

        // 1. set_keyboard_focus(true) must send _XEMBED XEMBED_REQUEST_FOCUS (opcode 3) to parent_a.
        win.last_input_time = 777;
        win.set_keyboard_focus(true);
        let mut saw_xembed_request = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && !saw_xembed_request {
            while let Some(ev) = host.poll_for_event().expect("poll host") {
                if let Event::ClientMessage(cm) = ev
                    && cm.window == parent_a
                    && c_ulong::from(cm.type_) == win.atom_xembed
                    && cm.data.as_data32()[1] == XEMBED_REQUEST_FOCUS as u32
                {
                    assert_eq!(cm.data.as_data32()[0], 777);
                    saw_xembed_request = true;
                    break;
                }
            }
            if !saw_xembed_request {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(
            saw_xembed_request,
            "set_keyboard_focus(true) on embedded window must send XEMBED_REQUEST_FOCUS to parent"
        );

        // 2. UnmapNotify clears KeyGate held state, mod_tracker, and pending_repeat_key.
        // Move X11 input focus off `win.win` onto `parent_a` and drain `FocusChanged(false)` BEFORE
        // seeding held state so `host.unmap_window(win.win)` cannot deliver `FocusOut`; only the
        // `UnmapNotify` handler can clear state.
        host.set_input_focus(
            x11rb::protocol::xproto::InputFocus::PARENT,
            parent_a,
            x11rb::CURRENT_TIME,
        )
        .expect("move focus off child to parent_a");
        host.flush().expect("flush focus move");
        let _ = host
            .get_input_focus()
            .expect("get_input_focus")
            .reply()
            .expect("get_input_focus reply");
        let focus_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < focus_deadline {
            win.poll_events(&mut evs);
            if evs.contains(&NativeEvent::FocusChanged(false)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            evs.contains(&NativeEvent::FocusChanged(false)),
            "moving focus to parent_a must drain FocusOut on child before UnmapNotify test"
        );
        evs.clear();

        let text_claims = crate::KeyClaims {
            field: crate::FieldClaim::Text,
            ..crate::KeyClaims::default()
        };
        win.keys.set(&text_claims, true);
        assert_eq!(
            win.keys.admit_and_resolve_key(
                Some(38),
                NativeKey::Char('а'),
                "а",
                NativeMods::default(),
                true,
                false
            ),
            (true, NativeKey::Char('а'))
        );
        win.pending_repeat_key = Some((38, 123));
        win.mod_tracker.on_key(NativeMods::default(), 0xFFE1, true);
        host.unmap_window(win.win as u32).expect("unmap child");
        host.flush().expect("flush unmap");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && win.pending_repeat_key.is_some() {
            win.poll_events(&mut evs);
            if win.pending_repeat_key.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(
            !evs.contains(&NativeEvent::FocusChanged(false)),
            "unmapping an already-unfocused child must not emit FocusOut; UnmapNotify alone must clear state"
        );
        assert!(
            win.pending_repeat_key.is_none(),
            "UnmapNotify must clear pending_repeat_key"
        );
        assert_eq!(
            win.mod_tracker.held, 0,
            "UnmapNotify must clear mod_tracker"
        );
        // Verify KeyGate held entry was cleared (with empty claims, release falls back to false & release key).
        win.keys.set(&crate::KeyClaims::default(), true);
        assert_eq!(
            win.keys.admit_and_resolve_key(
                Some(38),
                NativeKey::Unknown(0x06C1),
                "",
                NativeMods::default(),
                false,
                false
            ),
            (false, NativeKey::Unknown(0x06C1)),
            "UnmapNotify must clear held keys and press-time identity in KeyGate"
        );

        // 3. ReparentNotify ignores root (teardown) and updates win.parent + StructureNotifyMask on parent_b.
        host.map_window(win.win as u32).expect("remap child");
        host.reparent_window(win.win as u32, screen.root, 0, 0)
            .expect("reparent to root");
        host.flush().expect("flush reparent to root");
        let _ = host
            .get_input_focus()
            .expect("sync root reparent")
            .reply()
            .expect("sync root reparent reply");
        for _ in 0..5 {
            win.poll_events(&mut evs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            win.parent,
            c_ulong::from(parent_a),
            "ReparentNotify to root must not overwrite self.parent"
        );

        host.reparent_window(win.win as u32, parent_b, 0, 0)
            .expect("reparent to parent_b");
        host.flush().expect("flush reparent");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && win.parent != c_ulong::from(parent_b) {
            win.poll_events(&mut evs);
            if win.parent != c_ulong::from(parent_b) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert_eq!(
            win.parent,
            c_ulong::from(parent_b),
            "ReparentNotify must update self.parent to new parent"
        );

        evs.clear();
        host.configure_window(parent_b, &ConfigureWindowAux::new().width(320).height(240))
            .expect("resize parent_b");
        host.flush().expect("flush parent_b resize");
        let mut saw_parent_b_resize = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && !saw_parent_b_resize {
            win.poll_events(&mut evs);
            if evs.contains(&NativeEvent::Resize(320, 240)) {
                saw_parent_b_resize = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            saw_parent_b_resize,
            "re-selecting StructureNotifyMask on new parent must deliver ConfigureNotify resize"
        );

        // 4. DestroyNotify marks win.destroyed = true and prevents fatal Xlib BadWindow on subsequent calls.
        host.destroy_window(parent_b).expect("destroy parent_b");
        host.flush().expect("flush destroy parent_b");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && !win.destroyed {
            win.poll_events(&mut evs);
            if !win.destroyed {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(
            win.destroyed,
            "DestroyNotify on self.win must set self.destroyed = true"
        );
        assert!(win.raw_surface_handle().is_none());
        win.resize(128, 128);
        win.set_cursor(NativeCursor::Pointer);
        win.set_keyboard_focus(true);
        win.set_title("after destroy");
        win.set_visible(false);
        assert!(win.present_rgba8(4, 4, &[0u8; 64]).is_err());
        win.destroy();
        let _ = host.destroy_window(parent_a);
        let _ = host.flush();
    }

    #[test]
    fn x11_clipboard_get_retries_xa_string_when_utf8_string_rejected_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use std::sync::atomic::{AtomicBool, Ordering};
        use x11rb::connection::Connection;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{
            AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
            WindowClass,
        };

        let (owner_conn, screen_num) =
            x11rb::rust_connection::RustConnection::connect(None).expect("connect to X11 DISPLAY");
        let screen = &owner_conn.setup().roots[screen_num];
        let owner_win = owner_conn.generate_id().expect("owner xid");
        owner_conn
            .create_window(
                screen.root_depth,
                owner_win,
                screen.root,
                0,
                0,
                16,
                16,
                0,
                WindowClass::INPUT_OUTPUT,
                screen.root_visual,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .expect("create owner");
        let clipboard = owner_conn
            .intern_atom(false, b"CLIPBOARD")
            .expect("intern CLIPBOARD")
            .reply()
            .expect("CLIPBOARD reply")
            .atom;
        let utf8 = owner_conn
            .intern_atom(false, b"UTF8_STRING")
            .expect("intern UTF8_STRING")
            .reply()
            .expect("UTF8_STRING reply")
            .atom;
        owner_conn
            .set_selection_owner(owner_win, clipboard, x11rb::CURRENT_TIME)
            .expect("set selection owner");
        owner_conn.flush().expect("flush owner");

        let done = std::sync::Arc::new(AtomicBool::new(false));
        let saw_utf8_reject = std::sync::Arc::new(AtomicBool::new(false));
        let done_bg = std::sync::Arc::clone(&done);
        let reject_bg = std::sync::Arc::clone(&saw_utf8_reject);

        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !done_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                if let Ok(Some(Event::SelectionRequest(req))) = owner_conn.poll_for_event() {
                    let reply_prop = if req.target == utf8 {
                        reject_bg.store(true, Ordering::Release);
                        x11rb::NONE
                    } else if req.target == u32::from(AtomEnum::STRING) {
                        let prop = if req.property == x11rb::NONE {
                            req.target
                        } else {
                            req.property
                        };
                        let payload = b"Caf\xe9";
                        let _ = owner_conn.change_property(
                            PropMode::REPLACE,
                            req.requestor,
                            prop,
                            AtomEnum::STRING,
                            8,
                            payload.len() as u32,
                            payload,
                        );
                        prop
                    } else {
                        x11rb::NONE
                    };
                    let notify = SelectionNotifyEvent {
                        response_type: 31,
                        sequence: 0,
                        time: req.time,
                        requestor: req.requestor,
                        selection: req.selection,
                        target: req.target,
                        property: reply_prop,
                    };
                    let _ =
                        owner_conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                    let _ = owner_conn.flush();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            let _ = owner_conn.destroy_window(owner_win);
            let _ = owner_conn.flush();
        });

        let mut win = crate::NativeWindow::open(crate::ParentWindow::X11(0), 64, 64, "selection")
            .expect("X11 window");
        let super::super::ClipboardResponse::Pending(job) = win.request_clipboard() else {
            panic!("external selection must run off the pump");
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut events = Vec::new();
        let got = loop {
            win.poll_events(&mut events);
            if let Some(text) = job.try_result() {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "selection did not wake window"
            );
            win.wait_events_timeout(Some(200));
        };
        assert_eq!(win.clipboard_get(), got);
        done.store(true, Ordering::Release);
        handle.join().expect("clipboard owner");

        assert!(
            saw_utf8_reject.load(Ordering::Acquire),
            "clipboard_get must attempt UTF8_STRING before falling back to XA_STRING"
        );
        assert_eq!(
            got.as_deref(),
            Some("Café"),
            "clipboard_get must retry XA_STRING and decode Latin-1 when UTF8_STRING is rejected"
        );
    }

    #[test]
    fn x11_outbound_drag_release_uses_last_pos_and_set_ime_none_clears_preedit() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut win =
            X11Window::open_with_options(0, 128, 128, &super::super::WindowOpenOptions::default())
                .expect("open X11Window");
        // Seed pointer motion + Primary press on the real X11 window.
        let (conn, _) = x11rb::connect(None).expect("connect x11rb");
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ButtonPressEvent, ConnectionExt, EventMask, KeyButMask, MotionNotifyEvent,
        };
        let xid = win.win as u32;
        let motion = MotionNotifyEvent {
            response_type: 6,
            detail: x11rb::protocol::xproto::Motion::NORMAL,
            sequence: 0,
            time: 100,
            root: win.root_win as u32,
            event: xid,
            child: 0,
            root_x: 47,
            root_y: 29,
            event_x: 47,
            event_y: 29,
            state: KeyButMask::default(),
            same_screen: true,
        };
        let press = ButtonPressEvent {
            response_type: 4,
            detail: 1,
            sequence: 0,
            time: 101,
            root: win.root_win as u32,
            event: xid,
            child: 0,
            root_x: 47,
            root_y: 29,
            event_x: 47,
            event_y: 29,
            state: KeyButMask::default(),
            same_screen: true,
        };
        conn.send_event(false, xid, EventMask::POINTER_MOTION, motion)
            .expect("send MotionNotify");
        conn.send_event(false, xid, EventMask::BUTTON_PRESS, press)
            .expect("send ButtonPress");
        conn.flush().expect("flush");

        let mut drained = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline
            && !win.buttons_down.contains(NativeButton::Primary)
        {
            win.poll_events(&mut drained);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(win.buttons_down.contains(NativeButton::Primary));
        assert_eq!(win.last_pos, (47.0, 29.0));

        // 1. Outbound drag synthetic release must use tracked last_pos (47, 29), never (0, 0).
        drained.clear();
        win.outbound_drag_lmb_released = false;
        win.finish_outbound_drag();
        win.poll_events(&mut drained);
        drained.retain(|ev| !matches!(ev, NativeEvent::Expose));
        assert!(win.buttons_down.is_empty());
        assert_eq!(
            drained,
            vec![NativeEvent::PointerUp(
                NativeButton::Primary,
                47.0,
                29.0,
                NativeMods::default()
            )]
        );

        // 2. set_ime_cursor_rect(None) must clear active IME state and emit NativeImeEvent::Clear.
        assert!(
            !win.ime_state.is_null(),
            "X11Window::open_with_options must allocate ime_state"
        );
        unsafe {
            let st = &mut *win.ime_state;
            st.preedit = "nihongo".to_owned();
        }
        drained.clear();
        win.set_ime_cursor_rect(None);
        win.poll_events(&mut drained);
        assert!(
            drained.contains(&NativeEvent::Ime(NativeImeEvent::Clear)),
            "set_ime_cursor_rect(None) must emit NativeImeEvent::Clear; got {drained:?}"
        );

        win.destroy();
    }

    #[test]
    fn x11_active_preedit_clears_on_focus_out_destroy_notify_and_null_xic() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConnectionExt, EventMask, FocusOutEvent, NotifyDetail, NotifyMode,
        };

        // 1. Live X11 window with active preedit: FocusOut clears preedit, emits FocusChanged(false),
        //    and preserves held pointer buttons (X11 mid-click invariant).
        let mut win =
            X11Window::open_with_options(0, 128, 128, &super::super::WindowOpenOptions::default())
                .expect("open X11Window");
        assert!(!win.ime_state.is_null());
        win.buttons_down.insert(NativeButton::Primary);
        unsafe {
            (*win.ime_state).preedit = "kanji".to_owned();
        }
        let (conn, _) = x11rb::connect(None).expect("connect x11rb");
        let xid = win.win as u32;
        let focus_out = FocusOutEvent {
            response_type: 10,
            detail: NotifyDetail::NONLINEAR,
            sequence: 0,
            event: xid,
            mode: NotifyMode::NORMAL,
        };
        conn.send_event(false, xid, EventMask::FOCUS_CHANGE, focus_out)
            .expect("send FocusOut");
        conn.flush().expect("flush FocusOut");

        let mut drained = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline
            && !drained.contains(&NativeEvent::FocusChanged(false))
        {
            win.poll_events(&mut drained);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            drained.contains(&NativeEvent::Ime(NativeImeEvent::Clear)),
            "FocusOut with active preedit must emit NativeImeEvent::Clear; got {drained:?}"
        );
        assert!(
            drained.contains(&NativeEvent::FocusChanged(false)),
            "FocusOut must emit FocusChanged(false); got {drained:?}"
        );
        assert!(
            !drained.contains(&NativeEvent::PointerCancel),
            "FocusOut must preserve held pointer buttons without PointerCancel; got {drained:?}"
        );
        assert!(win.buttons_down.contains(NativeButton::Primary));

        // 2. Null XIC with active preedit: FocusOut and DestroyNotify clear local preedit safely
        //    without calling into XIC or blocking on a destroyed X window.
        let saved_xic = win.xic;
        win.xic = null_mut();
        unsafe {
            (*win.ime_state).preedit = "null_xic_focus".to_owned();
        }
        drained.clear();
        conn.send_event(false, xid, EventMask::FOCUS_CHANGE, focus_out)
            .expect("send FocusOut with null XIC");
        conn.flush().expect("flush FocusOut with null XIC");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline
            && !drained.contains(&NativeEvent::FocusChanged(false))
        {
            win.poll_events(&mut drained);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            drained.contains(&NativeEvent::Ime(NativeImeEvent::Clear)),
            "FocusOut with null XIC must still clear local preedit; got {drained:?}"
        );

        // Restore real XIC handle (so Drop frees it cleanly) and test DestroyNotify with active preedit.
        win.xic = saved_xic;
        unsafe {
            (*win.ime_state).preedit = "before_destroy".to_owned();
        }
        drained.clear();
        conn.destroy_window(xid).expect("destroy X11 window");
        conn.flush().expect("flush destroy");
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && !win.destroyed {
            win.poll_events(&mut drained);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            win.destroyed,
            "DestroyNotify must mark win.destroyed = true"
        );
        assert!(
            drained.contains(&NativeEvent::Ime(NativeImeEvent::Clear)),
            "DestroyNotify with active preedit must emit NativeImeEvent::Clear; got {drained:?}"
        );
        assert!(
            drained.contains(&NativeEvent::PointerCancel),
            "DestroyNotify with held Primary button must emit PointerCancel; got {drained:?}"
        );
        win.destroy();
    }

    #[test]
    fn x11_embedded_modifier_press_and_release_forward_to_parent() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{
            ConnectionExt, CreateWindowAux, EventMask, KeyButMask, KeyPressEvent, KeyReleaseEvent,
            WindowClass,
        };

        let (conn, screen_num) = x11rb::connect(None).expect("connect x11rb");
        let root = conn.setup().roots[screen_num].root;
        let parent_id = conn.generate_id().expect("generate parent window id");
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent_id,
            root,
            0,
            0,
            200,
            200,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .expect("create parent window");
        conn.map_window(parent_id).expect("map parent window");
        conn.flush().expect("flush parent window");

        let mut win = X11Window::open_with_options(
            parent_id,
            128,
            128,
            &super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded X11Window");
        let child_id = win.win as u32;
        let k2k = win.fns.keysym_to_keycode.expect("XKeysymToKeycode symbol");
        let shift_keycode = unsafe { k2k(win.dpy, 0xFFE1) };
        assert_ne!(shift_keycode, 0, "Xvfb display must map Shift_L keycode");

        let press = KeyPressEvent {
            response_type: 2,
            detail: shift_keycode,
            sequence: 0,
            time: 100,
            root,
            event: child_id,
            child: x11rb::NONE,
            root_x: 10,
            root_y: 10,
            event_x: 10,
            event_y: 10,
            state: KeyButMask::default(),
            same_screen: true,
        };
        let release = KeyReleaseEvent {
            response_type: 3,
            detail: shift_keycode,
            sequence: 0,
            time: 120,
            root,
            event: child_id,
            child: x11rb::NONE,
            root_x: 10,
            root_y: 10,
            event_x: 10,
            event_y: 10,
            state: KeyButMask::SHIFT,
            same_screen: true,
        };
        conn.send_event(false, child_id, EventMask::KEY_PRESS, press)
            .expect("send Shift_L press");
        conn.send_event(false, child_id, EventMask::KEY_RELEASE, release)
            .expect("send Shift_L release");
        conn.flush().expect("flush Shift_L press/release");

        let mut drained = Vec::new();
        let mut parent_press = false;
        let mut parent_release = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && !(parent_press && parent_release) {
            win.poll_events(&mut drained);
            while let Some(ev) = conn.poll_for_event().expect("poll parent X11 events") {
                match ev {
                    Event::KeyPress(k) if k.event == parent_id && k.detail == shift_keycode => {
                        parent_press = true;
                    }
                    Event::KeyRelease(k) if k.event == parent_id && k.detail == shift_keycode => {
                        parent_release = true;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert!(
            parent_press && parent_release,
            "embedded X11 must forward Shift_L press & release to parent (press={parent_press}, release={parent_release})"
        );
        let mod_events: Vec<NativeMods> = drained
            .iter()
            .filter_map(|e| match *e {
                NativeEvent::ModifiersChanged(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(
            mod_events,
            vec![
                NativeMods {
                    shift: true,
                    ..NativeMods::default()
                },
                NativeMods::default(),
            ],
            "child must emit ModifiersChanged on Shift_L press and release; got {drained:?}"
        );
        assert!(
            !drained
                .iter()
                .any(|e| matches!(e, NativeEvent::KeyPassed { .. })),
            "modifier press/release must emit ModifiersChanged, not KeyPassed; got {drained:?}"
        );

        win.destroy();
        let _ = conn.destroy_window(parent_id);
        let _ = conn.flush();
    }

    #[test]
    fn x11_background_pixel_preserves_transparent_argb32_and_opaque_depths() {
        let slate = [0x1A, 0x1D, 0x24, 0xFF];
        assert_eq!(
            x11_background_pixel(32, crate::Backdrop::Translucent, slate),
            0x0000_0000,
            "translucent ARGB32 window must keep transparent background pixel"
        );
        assert_eq!(
            x11_background_pixel(32, crate::Backdrop::Frosted, slate),
            0x0000_0000,
            "frosted ARGB32 window must keep transparent background pixel"
        );
        assert_eq!(
            x11_background_pixel(32, crate::Backdrop::Opaque, slate),
            0xFF1A_1D24,
            "opaque 32-bit window must set full alpha byte 0xFF_RRGGBB"
        );
        assert_eq!(
            x11_background_pixel(24, crate::Backdrop::Opaque, slate),
            0x001A_1D24,
            "opaque 24-bit TrueColor window must encode 0x00_RRGGBB"
        );
        assert_eq!(
            x11_background_pixel(24, crate::Backdrop::Translucent, slate),
            0x001A_1D24,
            "24-bit visual has no alpha channel and uses 0x00_RRGGBB"
        );
    }

    #[test]
    fn x11_embedded_follows_parent_resizes_after_set_size_and_defers_xresize_to_present_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, WindowClass,
        };

        let (host, screen_num) =
            x11rb::rust_connection::RustConnection::connect(None).expect("connect to X11 DISPLAY");
        let screen = &host.setup().roots[screen_num];
        let parent = host.generate_id().expect("xid parent");
        let aux = CreateWindowAux::new()
            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY);
        host.create_window(
            screen.root_depth,
            parent,
            screen.root,
            0,
            0,
            240,
            180,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &aux,
        )
        .expect("create parent");
        host.map_window(parent).expect("map parent");
        host.flush().expect("flush parent");

        let mut win = super::super::NativeWindow::open_with_options(
            super::super::ParentWindow::X11(parent),
            240,
            180,
            "r1-r2-test",
            super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded NativeWindow");
        let child_xid = match win.raw_surface_handle() {
            Some(crate::RawSurfaceHandle::Xlib { window, .. }) => window as u32,
            other => panic!("expected Xlib surface handle, got {other:?}"),
        };

        // Initial host `set_size` once (simulates plugin host setting initial size / grip drag).
        win.set_host_sized();
        win.resize(260, 190);
        let init_rgba = vec![0xFFu8; 260 * 190 * 4];
        win.present_rgba8(260, 190, &init_rgba)
            .expect("initial present");
        host.configure_window(parent, &ConfigureWindowAux::new().width(260).height(190))
            .expect("sync parent to initial host size");
        host.flush().expect("flush parent sync");
        let _ = host
            .get_geometry(parent)
            .expect("geom")
            .reply()
            .expect("reply");

        let mut evs = Vec::new();
        win.poll_events(&mut evs);

        // Now resize ONLY the parent window 30 times without calling `set_size` again.
        let mut presented = 0usize;
        for step in 1..=30u32 {
            let target_w = 260 + step * 4;
            let target_h = 190 + step * 3;
            let prev_child_geom = host
                .get_geometry(child_xid)
                .expect("prev child geom")
                .reply()
                .expect("prev child geom reply");

            host.configure_window(
                parent,
                &ConfigureWindowAux::new().width(target_w).height(target_h),
            )
            .expect("resize parent");
            host.flush().expect("flush parent resize");

            // Poll until X11 delivers parent ConfigureNotify.
            let mut saw_resize = None;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline && saw_resize.is_none() {
                evs.clear();
                win.poll_events(&mut evs);
                for ev in &evs {
                    if let NativeEvent::Resize(w, h) = *ev {
                        saw_resize = Some((w, h));
                    }
                }
                if saw_resize.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            assert_eq!(
                saw_resize,
                Some((target_w, target_h)),
                "R1: step {step} must follow parent resize after initial set_size"
            );

            // R2: before presenting, child X11 window geometry must NOT have jumped prematurely.
            let mid_child_geom = host
                .get_geometry(child_xid)
                .expect("mid child geom")
                .reply()
                .expect("mid child geom reply");
            assert_eq!(
                (
                    u32::from(mid_child_geom.width),
                    u32::from(mid_child_geom.height)
                ),
                (
                    u32::from(prev_child_geom.width),
                    u32::from(prev_child_geom.height)
                ),
                "R2: step {step} must defer XResizeWindow until presentation"
            );

            // Alternate GPU prepare_gpu_present and CPU present_rgba8 across steps.
            if step % 2 == 0 {
                win.prepare_gpu_present(target_w, target_h);
            } else {
                let frame = vec![0x80u8; (target_w * target_h * 4) as usize];
                win.present_rgba8(target_w, target_h, &frame)
                    .expect("CPU present during drag");
            }
            presented += 1;

            let after_child_geom = host
                .get_geometry(child_xid)
                .expect("after child geom")
                .reply()
                .expect("after child geom reply");
            let after_parent_geom = host
                .get_geometry(parent)
                .expect("after parent geom")
                .reply()
                .expect("after parent geom reply");
            assert_eq!(
                (
                    u32::from(after_child_geom.width),
                    u32::from(after_child_geom.height)
                ),
                (
                    u32::from(after_parent_geom.width),
                    u32::from(after_parent_geom.height)
                ),
                "R1+R2: step {step} child window geometry must match parent after present"
            );
        }
        assert_eq!(presented, 30, "all 30 drag steps must present");

        // Verify stale parent ConfigureNotify protection: host `set_size` while parent stays at
        // its old size (or receives an earlier WM resize before host size presents) must NOT snap
        // back or clobber the newer pending host size.
        let host_w = 420u32;
        let host_h = 320u32;
        win.resize(host_w, host_h);
        // Trigger both a no-op parent move and an earlier WM parent resize before present.
        host.configure_window(
            parent,
            &ConfigureWindowAux::new().x(1).y(1).width(390).height(290),
        )
        .expect("earlier parent configure while host resize is pending");
        host.flush().expect("flush earlier parent configure");
        std::thread::sleep(std::time::Duration::from_millis(15));
        evs.clear();
        win.poll_events(&mut evs);
        assert!(
            !evs.iter().any(|e| matches!(e, NativeEvent::Resize(..))),
            "stale/earlier parent ConfigureNotify must not clobber pending host set_size; got {evs:?}"
        );
        win.prepare_gpu_present(host_w, host_h);
        let final_child = host
            .get_geometry(child_xid)
            .expect("final child geom")
            .reply()
            .expect("final child geom reply");
        assert_eq!(
            (u32::from(final_child.width), u32::from(final_child.height)),
            (host_w, host_h),
            "host set_size must be applied atomically on present"
        );

        drop(win);
        let _ = host.destroy_window(parent);
        let _ = host.flush();
    }

    #[test]
    fn x11_embedded_same_size_resize_does_not_swallow_subsequent_parent_drag_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass,
        };

        let (host, screen_num) = x11rb::connect(None).expect("connect to X11 DISPLAY");
        let screen = &host.setup().roots[screen_num];
        let parent = host.generate_id().expect("xid");
        host.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent,
            screen.root,
            0,
            0,
            300,
            220,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create parent");
        host.map_window(parent).expect("map parent");
        host.flush().expect("flush");
        let _ = host
            .get_geometry(parent)
            .expect("geom")
            .reply()
            .expect("reply");

        let mut win = super::super::NativeWindow::open_with_options(
            super::super::ParentWindow::X11(parent),
            300,
            220,
            "r1a-same-size",
            super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded");
        win.set_host_sized();
        // Present at W0 = 300x220 so applied_win_size == (300, 220).
        win.prepare_gpu_present(300, 220);
        let mut evs = Vec::new();
        win.poll_events(&mut evs);

        // Host calls set_size(W0) redundantly on an idle UI with NO subsequent present.
        win.resize(300, 220);

        // Now parent resizes to W1 = 360x260.
        host.configure_window(parent, &ConfigureWindowAux::new().width(360).height(260))
            .expect("resize parent to W1");
        host.flush().expect("flush W1");

        let mut saw_resize = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && saw_resize.is_none() {
            evs.clear();
            win.poll_events(&mut evs);
            for ev in &evs {
                if let NativeEvent::Resize(w, h) = *ev {
                    saw_resize = Some((w, h));
                }
            }
            if saw_resize.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        assert_eq!(
            saw_resize,
            Some((360, 260)),
            "R1-a: same-size resize() without present must NOT swallow subsequent parent drag"
        );

        drop(win);
        let _ = host.destroy_window(parent);
        let _ = host.flush();
    }

    #[test]
    fn x11_embedded_ignores_lagging_superseded_host_size_after_present_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass,
        };

        let (host, screen_num) = x11rb::connect(None).expect("connect to X11 DISPLAY");
        let screen = &host.setup().roots[screen_num];
        let parent = host.generate_id().expect("xid");
        host.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent,
            screen.root,
            0,
            0,
            300,
            220,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create parent");
        host.map_window(parent).expect("map parent");
        host.flush().expect("flush");
        let _ = host
            .get_geometry(parent)
            .expect("geom")
            .reply()
            .expect("reply");

        let mut win = super::super::NativeWindow::open_with_options(
            super::super::ParentWindow::X11(parent),
            300,
            220,
            "r1b-lagging-echo",
            super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded");
        win.set_host_sized();
        let mut evs = Vec::new();
        win.poll_events(&mut evs);

        // Grip drag: host issues w1 (340x240) -> present -> w2 (380x280) -> present while parent
        // still lags behind.
        win.resize(340, 240);
        win.prepare_gpu_present(340, 240);
        win.resize(380, 280);
        win.prepare_gpu_present(380, 280);

        // Parent now delivers lagging ConfigureNotify for superseded w1 (340x240) AFTER w2 presented.
        host.configure_window(parent, &ConfigureWindowAux::new().width(340).height(240))
            .expect("lagging parent w1");
        host.flush().expect("flush w1");
        std::thread::sleep(std::time::Duration::from_millis(15));
        evs.clear();
        win.poll_events(&mut evs);
        assert!(
            !evs.iter().any(|e| matches!(e, NativeEvent::Resize(..))),
            "R1-b: lagging superseded host size w1 after w2 present must NOT bounce child back; got {evs:?}"
        );

        // Parent catches up to w2 (380x280), then user drags parent to brand-new w3 (440x320).
        host.configure_window(parent, &ConfigureWindowAux::new().width(380).height(280))
            .expect("parent catch-up w2");
        host.flush().expect("flush w2");
        std::thread::sleep(std::time::Duration::from_millis(10));
        evs.clear();
        win.poll_events(&mut evs);

        host.configure_window(parent, &ConfigureWindowAux::new().width(440).height(320))
            .expect("brand-new parent drag w3");
        host.flush().expect("flush w3");
        let mut saw_w3 = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline && saw_w3.is_none() {
            evs.clear();
            win.poll_events(&mut evs);
            for ev in &evs {
                if let NativeEvent::Resize(w, h) = *ev {
                    saw_w3 = Some((w, h));
                }
            }
            if saw_w3.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        assert_eq!(
            saw_w3,
            Some((440, 320)),
            "R1-b: new host drag w3 must be followed immediately"
        );

        drop(win);
        let _ = host.destroy_window(parent);
        let _ = host.flush();
    }

    #[test]
    fn x11_embedded_parent_resize_during_pending_host_resize_is_not_lost_on_xvfb() {
        // anti-slop:allow-silent-return X11 integration test requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, WindowClass,
        };

        let (host, screen_num) = x11rb::connect(None).expect("connect to X11 DISPLAY");
        let screen = &host.setup().roots[screen_num];
        let parent = host.generate_id().expect("xid");
        host.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent,
            screen.root,
            0,
            0,
            300,
            220,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create parent");
        host.map_window(parent).expect("map parent");
        host.flush().expect("flush");
        let _ = host
            .get_geometry(parent)
            .expect("geom")
            .reply()
            .expect("reply");

        let mut win = super::super::NativeWindow::open_with_options(
            super::super::ParentWindow::X11(parent),
            300,
            220,
            "r1c-pending-parent",
            super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded");
        win.set_host_sized();
        let mut evs = Vec::new();
        win.poll_events(&mut evs);

        // Stage host resize w1 (360x260) (pending, not yet flushed).
        win.resize(360, 260);
        // Simultaneously parent drags to unrelated w_host (450x330) — last resize event from host.
        host.configure_window(parent, &ConfigureWindowAux::new().width(450).height(330))
            .expect("parent drag to w_host");
        host.flush().expect("flush w_host");
        std::thread::sleep(std::time::Duration::from_millis(15));

        // Poll while w1 is still pending: w1 must not be clobbered ahead of present.
        evs.clear();
        win.poll_events(&mut evs);
        assert!(
            !evs.iter().any(|e| matches!(e, NativeEvent::Resize(..))),
            "pending host resize must not be clobbered before present"
        );

        // Send a move-only parent configure BEFORE flush (same live size 450x330): must NOT wipe
        // the saved deferred parent resize.
        host.configure_window(parent, &ConfigureWindowAux::new().x(4).y(4))
            .expect("move-only parent configure before flush");
        host.flush().expect("flush move before flush");
        std::thread::sleep(std::time::Duration::from_millis(15));
        evs.clear();
        win.poll_events(&mut evs);
        assert!(
            !evs.iter().any(|e| matches!(e, NativeEvent::Resize(..))),
            "move-only configure while still pending must not clobber host resize"
        );

        // Flush/present w1, then send another move-only parent configure AFTER flush: deferred
        // mismatch must still emit Resize(450, 330) rather than being dropped as unchanged size.
        win.prepare_gpu_present(360, 260);
        host.configure_window(parent, &ConfigureWindowAux::new().x(8).y(8))
            .expect("move-only parent configure after flush");
        host.flush().expect("flush move after flush");
        std::thread::sleep(std::time::Duration::from_millis(15));
        evs.clear();
        win.poll_events(&mut evs);
        assert!(
            evs.contains(&NativeEvent::Resize(450, 330)),
            "R1-c: deferred parent resize must survive move-only configures before and after flush; got {evs:?}"
        );

        drop(win);
        let _ = host.destroy_window(parent);
        let _ = host.flush();
    }

    fn build_xsettings_payload(
        byte_order: u8,
        entries: &[(&str, XsettingsTestVal<'_>)],
    ) -> Vec<u8> {
        let le = matches!(byte_order, 0 | b'l');
        let push_u16 = |buf: &mut Vec<u8>, v: u16| {
            buf.extend_from_slice(&if le { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        let push_u32 = |buf: &mut Vec<u8>, v: u32| {
            buf.extend_from_slice(&if le { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        let push_i32 = |buf: &mut Vec<u8>, v: i32| {
            buf.extend_from_slice(&if le { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        let mut out = Vec::new();
        out.extend_from_slice(&[byte_order, 0, 0, 0]);
        push_u32(&mut out, 1); // serial
        push_u32(&mut out, entries.len() as u32);
        for &(name, ref val) in entries {
            match *val {
                XsettingsTestVal::Int(v) => {
                    out.push(0);
                    out.push(0);
                    push_u16(&mut out, name.len() as u16);
                    out.extend_from_slice(name.as_bytes());
                    while out.len() % 4 != 0 {
                        out.push(0);
                    }
                    push_u32(&mut out, 0);
                    push_i32(&mut out, v);
                }
                XsettingsTestVal::Str(s) => {
                    out.push(1);
                    out.push(0);
                    push_u16(&mut out, name.len() as u16);
                    out.extend_from_slice(name.as_bytes());
                    while out.len() % 4 != 0 {
                        out.push(0);
                    }
                    push_u32(&mut out, 0);
                    push_u32(&mut out, s.len() as u32);
                    out.extend_from_slice(s.as_bytes());
                    while out.len() % 4 != 0 {
                        out.push(0);
                    }
                }
                XsettingsTestVal::Color([r, g, b, a]) => {
                    out.push(2);
                    out.push(0);
                    push_u16(&mut out, name.len() as u16);
                    out.extend_from_slice(name.as_bytes());
                    while out.len() % 4 != 0 {
                        out.push(0);
                    }
                    push_u32(&mut out, 0);
                    for c in [r, g, b, a] {
                        push_u16(&mut out, c);
                    }
                }
            }
        }
        out
    }

    enum XsettingsTestVal<'a> {
        Int(i32),
        Str(&'a str),
        Color([u16; 4]),
    }

    #[test]
    fn xsettings_parser_handles_endianness_precedence_and_malformed_inputs() {
        // 1. Standard numeric X11 LSBFirst (0) and MSBFirst (1) byte-order markers used by
        // GTK/GNOME/XFCE XSETTINGS daemons.
        let num_le = build_xsettings_payload(
            0,
            &[
                ("Xft/DPI", XsettingsTestVal::Int(120 * 1024)),
                ("Gdk/UnscaledDPI", XsettingsTestVal::Int(144 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&num_le), Some(1.5));
        let num_be = build_xsettings_payload(
            1,
            &[
                ("Gdk/UnscaledDPI", XsettingsTestVal::Int(-1)),
                ("Xft/DPI", XsettingsTestVal::Int(192 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&num_be), Some(2.0));

        // 2. ASCII compatibility: little-endian ('l') Gdk/UnscaledDPI (144 DPI = 1.5x) takes
        // precedence over Xft/DPI (1.25x).
        let le_both = build_xsettings_payload(
            b'l',
            &[
                ("Net/ThemeName", XsettingsTestVal::Str("Adwaita-dark")),
                ("Net/Accent", XsettingsTestVal::Color([1, 2, 3, 65535])),
                ("Xft/DPI", XsettingsTestVal::Int(120 * 1024)),
                ("Gdk/UnscaledDPI", XsettingsTestVal::Int(144 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&le_both), Some(1.5));

        // 3. Big-endian ('B') Xft/DPI fallback when Gdk/UnscaledDPI is absent or unset (-1).
        let be_xft = build_xsettings_payload(
            b'B',
            &[
                ("Gdk/UnscaledDPI", XsettingsTestVal::Int(-1)),
                ("Xft/DPI", XsettingsTestVal::Int(192 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&be_xft), Some(2.0));

        // 3. Gdk/UnscaledDPI combined with Gdk/WindowScalingFactor (GNOME 200% X11).
        let gnome_2x = build_xsettings_payload(
            b'l',
            &[
                ("Gdk/WindowScalingFactor", XsettingsTestVal::Int(2)),
                ("Gdk/UnscaledDPI", XsettingsTestVal::Int(96 * 1024)),
                ("Xft/DPI", XsettingsTestVal::Int(192 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&gnome_2x), Some(2.0));

        // 4. Malformed / truncated inputs must never panic and must return None.
        assert_eq!(parse_xsettings_dpi(&[]), None);
        assert_eq!(parse_xsettings_dpi(&[b'l'; 11]), None);
        assert_eq!(parse_xsettings_dpi(&[b'X'; 24]), None);
        // Huge n_settings count (u32::MAX) rejected immediately.
        let mut huge_count = vec![b'l', 0, 0, 0, 1, 0, 0, 0];
        huge_count.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_xsettings_dpi(&huge_count), None);
        // Every prefix truncation of a valid payload returns None safely.
        for cut in 0..le_both.len() {
            assert_eq!(
                parse_xsettings_dpi(&le_both[..cut]),
                None,
                "truncated payload at {cut} bytes must return None"
            );
        }
        // Unknown setting type (9) rejected cleanly.
        let mut bad_type = le_both.clone();
        bad_type[12] = 9;
        assert_eq!(parse_xsettings_dpi(&bad_type), None);
    }

    #[test]
    fn xft_dpi_and_randr_physical_dpi_parsing_cover_edge_cases() {
        assert_eq!(parse_xft_dpi_str("Xft.dpi:\t144\n"), Some(1.5));
        assert_eq!(parse_xft_dpi_str("  Xft.dpi: 192.0  "), Some(2.0));
        assert_eq!(parse_xft_dpi_str("Xft.antialias: 1\n"), None);
        assert_eq!(parse_xft_dpi_str("Xft.dpi: -96"), None);
        assert_eq!(parse_xft_dpi_str("Xft.dpi: NaN"), None);
    }

    #[test]
    fn xi2_smooth_scroll_state_computes_fractional_deltas_resyncs_and_deduplicates() {
        let mut st = Xi2ScrollState::default();
        // No scroll valuators yet: legacy Button4..7 must NOT be suppressed.
        assert!(!st.should_suppress_legacy_scroll_button(10, 2, 4, true, false));

        // Register vertical (increment +15.0) and inverted horizontal (increment -10.0) scroll axes.
        st.upsert_scroll(10, 3, true, 15.0);
        st.upsert_scroll(10, 2, false, -10.0);
        // First motion without prior baseline seeds baseline without emitting a bogus jump.
        assert_eq!(st.on_motion_valuator(10, 2, 3, 100.0), None);
        // +3.75 on vertical (+increment = Button5 down -> negative dy = -0.25).
        let (dx, dy) = st
            .on_motion_valuator(10, 2, 3, 103.75)
            .expect("fractional vertical delta");
        assert!((dx - 0.0).abs() < 1e-6 && (dy - -0.25).abs() < 1e-6);
        // -15.0 on vertical -> +1.0 (scroll up).
        let (_, dy_up) = st
            .on_motion_valuator(10, 2, 3, 88.75)
            .expect("upward vertical delta");
        assert!((dy_up - 1.0).abs() < 1e-6);

        // Device-change baseline sync prevents a jump when switching devices.
        st.sync_valuator_baseline(10, 2, 500.0);
        // On inverted horizontal (increment = -10.0), delta -5.0 => -5 / -10 = +0.5 (right).
        let (hdx, hdy) = st
            .on_motion_valuator(10, 2, 2, 495.0)
            .expect("fractional horizontal delta");
        assert!((hdx - 0.5).abs() < 1e-6 && (hdy - 0.0).abs() < 1e-6);

        // Emulated Button4..7 suppressed while active; synthetic send_event and Button1 kept.
        assert!(st.should_suppress_legacy_scroll_button(10, 2, 4, true, false));
        assert!(st.should_suppress_legacy_scroll_button(10, 2, 7, true, false));
        assert!(!st.should_suppress_legacy_scroll_button(10, 2, 4, false, false));
        assert!(!st.should_suppress_legacy_scroll_button(10, 2, 4, true, true));
        assert!(!st.should_suppress_legacy_scroll_button(10, 2, 1, true, false));
    }

    #[test]
    fn xi2_enter_leave_reentry_discards_scroll_accumulated_outside_window() {
        // Path A: Leave -> user scrolls +600.0 over another window -> Enter refreshes baseline to
        // current server value (700.0) -> next tick (715.0) emits exact -1.0 detent, never -41.0.
        let mut st = Xi2ScrollState::default();
        st.upsert_scroll(10, 3, true, 15.0);
        st.sync_valuator_baseline(10, 3, 100.0);
        let (_, dy_before) = st
            .on_motion_valuator(10, 2, 3, 115.0)
            .expect("normal scroll before leave");
        assert!((dy_before - -1.0).abs() < 1e-6);

        // LeaveNotify clears baseline; EnterNotify re-queries server baseline at 700.0.
        st.reset_baselines();
        st.sync_valuator_baseline(10, 3, 700.0);
        let (dx, dy) = st
            .on_motion_valuator(10, 2, 3, 715.0)
            .expect("single scroll tick after re-enter");
        assert!(
            dx.abs() < 1e-6 && (dy - -1.0).abs() < 1e-6,
            "expected -1.0 detent after baseline resync on re-entry, got ({dx}, {dy})"
        );

        // Path B: Fallback when XIQueryDevice fails on EnterNotify (`reset_baselines` leaves
        // `last_value = None`): first motion at 1500.0 seeds baseline without emitting a giant jump,
        // and the subsequent tick at 1515.0 emits exact -1.0 detent.
        st.reset_baselines();
        assert_eq!(
            st.on_motion_valuator(10, 2, 3, 1500.0),
            None,
            "first motion after baseline clear must seed instead of dumping stale delta"
        );
        let (_, dy_next) = st
            .on_motion_valuator(10, 2, 3, 1515.0)
            .expect("subsequent scroll tick after re-seed");
        assert!((dy_next - -1.0).abs() < 1e-6);
    }

    #[test]
    fn x11_modifier_keysym_includes_altgr_and_numlock() {
        assert!(X11ModTracker::is_modifier_keysym(0xFFE1)); // Shift_L
        assert!(X11ModTracker::is_modifier_keysym(0xFE03)); // XK_ISO_Level3_Shift (AltGr)
        assert!(X11ModTracker::is_modifier_keysym(0xFF7F)); // XK_Num_Lock
        assert!(!X11ModTracker::is_modifier_keysym(0x0061)); // 'a'
        assert!(!X11ModTracker::is_modifier_keysym(0xFF0D)); // Return
    }

    #[test]
    fn x11_shm_put_image_failure_retires_shm_and_falls_back_or_errors() {
        assert!(!shm_put_image_succeeded(0));
        assert!(shm_put_image_succeeded(1));
        assert_eq!(x11_cpu_surface_alpha(32), CpuSurfaceAlpha::AlphaAware);
        assert_eq!(x11_cpu_surface_alpha(24), CpuSurfaceAlpha::Opaque);
        assert_eq!(x11_cpu_surface_alpha(16), CpuSurfaceAlpha::Opaque);

        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut win =
            X11Window::open_with_options(0, 32, 32, &super::super::WindowOpenOptions::default())
                .expect("open X11 window under DISPLAY");
        unsafe extern "C" fn failing_shm_put_image(
            _: Ptr,
            _: c_ulong,
            _: Ptr,
            _: *mut XImage,
            _: c_int,
            _: c_int,
            _: c_int,
            _: c_int,
            _: c_uint,
            _: c_uint,
            _: c_int,
        ) -> c_int {
            0
        }
        unsafe extern "C" fn failing_create_image(
            _: Ptr,
            _: Ptr,
            _: c_uint,
            _: c_int,
            _: c_int,
            _: *mut c_char,
            _: c_uint,
            _: c_uint,
            _: c_int,
            _: c_int,
        ) -> *mut XImage {
            null_mut()
        }

        let frame = vec![0xffu8; 32 * 32 * 4];
        if let Some(fns) = win.shm_fns.as_mut() {
            fns.put_image = failing_shm_put_image;
            // XShmPutImage returns 0 -> must retire MIT-SHM cleanly and succeed via XPutImage fallback.
            win.present_rgba8(32, 32, &frame)
                .expect("failing XShmPutImage must fall back to XPutImage");
            assert!(
                win.shm_disabled && !win.uses_mit_shm(),
                "failed XShmPutImage must retire MIT-SHM and drop shm buffer"
            );
        }
        // When fallback image creation also fails, present_rgba8 must propagate Err(PresentFailed).
        win.fns.create_image = failing_create_image;
        assert!(matches!(
            win.present_rgba8(32, 32, &frame),
            Err(WindowError::PresentFailed)
        ));
    }

    #[test]
    fn x11_uninitialized_visibility_is_not_treated_as_visible_before_map_notify() {
        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let mut win =
            X11Window::open_with_options(0, 64, 64, &super::super::WindowOpenOptions::default())
                .expect("open X11 window under DISPLAY");
        // Before any MapNotify / VisibilityNotify is processed, mapped == None must report
        // view_hidden = true and occlusion_bits = 0 (not authoritatively visible).
        assert_eq!(win.mapped, None);
        assert_eq!(win.visibility_state(), (true, true, 0));

        // Once mapped and unobscured, visibility_state reports visible (occlusion_bits = 1 << 1).
        win.mapped = Some(true);
        win.visibility_obscured = Some(false);
        assert_eq!(win.visibility_state(), (false, true, 1 << 1));

        // Fully obscured clears occlusion visibility bit.
        win.visibility_obscured = Some(true);
        assert_eq!(win.visibility_state(), (false, true, 0));

        // Explicit hide resets mapped = Some(false) -> hidden.
        win.set_visible(false);
        assert_eq!(win.visibility_state(), (true, true, 0));
    }

    #[test]
    fn x11_pick_crtc_refresh_hz_tracks_same_scale_monitor_moves() {
        let crtcs: Vec<X11CrtcRefresh> =
            vec![((0, 0, 1920, 1080), 60.0), ((1920, 0, 2560, 1440), 144.0)];
        // Window on left 60 Hz monitor.
        assert_eq!(
            pick_x11_crtc_refresh_hz(&crtcs, (100, 100, 800, 600)),
            Some(60.0)
        );
        // Window mostly on right 144 Hz monitor (same scale).
        assert_eq!(
            pick_x11_crtc_refresh_hz(&crtcs, (1800, 100, 800, 600)),
            Some(144.0)
        );
        // Window fully on right 144 Hz monitor.
        assert_eq!(
            pick_x11_crtc_refresh_hz(&crtcs, (2100, 200, 800, 600)),
            Some(144.0)
        );
    }

    #[test]
    fn x11_sparse_damage_present_matches_full_frame_bit_exact_with_zero_steady_xsync() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt, ImageFormat, StackMode};

        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let (conn, screen_num) = x11rb::connect(None).expect("connect x11rb to DISPLAY");
        let screen = &conn.setup().roots[screen_num];
        let screen_w = u32::from(screen.width_in_pixels);
        let screen_h = u32::from(screen.height_in_pixels);
        // Keep the window strictly inside the Xvfb root geometry (default 640x480) so XGetImage
        // never hits BadMatch on clipped rows, while remaining large enough that 32x32 < 2%.
        let w = screen_w.min(400);
        let h = screen_h.min(400);
        assert!(
            w >= 256 && h >= 256,
            "Xvfb screen ({screen_w}x{screen_h}) too small for sparse-damage parity test"
        );
        let pos_x = (screen_w - w) as i32;
        let pos_y = (screen_h - h) as i32;

        let mut win =
            X11Window::open_with_options(0, w, h, &super::super::WindowOpenOptions::default())
                .expect("open X11 window under DISPLAY");
        // Park at the bottom-right corner and raise above any concurrent test windows at (0, 0).
        conn.configure_window(
            win.win as u32,
            &ConfigureWindowAux::new()
                .x(pos_x)
                .y(pos_y)
                .stack_mode(StackMode::ABOVE),
        )
        .expect("position/raise X11 test window")
        .check()
        .expect("sync position/raise");

        // Build an initial deterministic pattern across all w*h pixels.
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                rgba[off] = ((x * 5 + y) & 0xFF) as u8;
                rgba[off + 1] = ((y * 3 + 41) & 0xFF) as u8;
                rgba[off + 2] = (((x ^ y) * 7) & 0xFF) as u8;
                rgba[off + 3] = 255;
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

        // Frame 1: warm slot 0 (full present).
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            None,
        )
        .expect("frame 1 present");

        // Frame 2: small 16x16 update to warm slot 1 (second MIT-SHM buffer).
        let warm_rect = [16, 16, 16, 16];
        paint_rect(&mut rgba, warm_rect, [12, 220, 44, 255]);
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            Some(&[warm_rect]),
        )
        .expect("frame 2 present");

        // Allow Xvfb to deliver XShmCompletionEvent for slot 0 before steady-state Frame 3.
        let mut drained = Vec::new();
        let wait_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while win.shm_bufs[0]
            .as_ref()
            .is_some_and(|s| s.pending_serial.is_some())
            && std::time::Instant::now() < wait_deadline
        {
            win.poll_events(&mut drained);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        // Frame 3 (steady state): sparse 32x32 px update on the large surface!
        let sparse_rect = [200, 150, 32, 32];
        paint_rect(&mut rgba, sparse_rect, [240, 30, 180, 255]);
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            Some(&[sparse_rect]),
        )
        .expect("steady-state sparse damage present");

        let (converted_px, blitted_px, rect_count, xsync_count) = win.last_present_stats();
        let total_px = (w * h) as usize;
        assert!(
            win.uses_mit_shm(),
            "Xvfb test must exercise MIT-SHM double-buffered path"
        );
        assert_eq!(rect_count, 1, "steady-state sparse update must blit 1 rect");
        assert_eq!(
            blitted_px,
            32 * 32,
            "blitted pixels must equal exact 32x32 damage rect"
        );
        assert!(
            converted_px * 100 < total_px * 2,
            "converted pixels ({converted_px}) must be < 2% of surface ({total_px})"
        );
        assert_eq!(
            xsync_count, 0,
            "steady-state double-buffered MIT-SHM present must issue zero blocking XSync calls"
        );

        let read_window_rgb = |win: &X11Window| -> Vec<u8> {
            unsafe {
                if let Some(xsync) = win.fns.sync {
                    xsync(win.dpy, 0);
                } else {
                    (win.fns.flush)(win.dpy);
                }
            }
            let reply = conn
                .get_image(
                    ImageFormat::Z_PIXMAP,
                    win.win as u32,
                    0,
                    0,
                    w as u16,
                    h as u16,
                    !0u32,
                )
                .expect("send GetImage")
                .reply()
                .expect("GetImage reply");
            assert_eq!(
                reply.data.len(),
                (w * h * 4) as usize,
                "expected 32bpp ZPixmap readback"
            );
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            // Compare RGB channels (masking padding byte on depth-24 servers).
            for px in reply.data.as_chunks::<4>().0 {
                out.extend_from_slice(&px[..3]);
            }
            out
        };

        let partial_pixels = read_window_rgb(&win);
        // Verify readback actually contains both the sparse 32x32 update and untouched Frame 1 pixels.
        let check_pixel = |buf: &[u8], x: u32, y: u32, expected_rgba: [u8; 4]| {
            let off = ((y * w + x) * 3) as usize;
            assert_eq!(
                &buf[off..off + 3],
                &[expected_rgba[2], expected_rgba[1], expected_rgba[0]],
                "readback mismatch at ({x}, {y})"
            );
        };
        check_pixel(&partial_pixels, 210, 160, [240, 30, 180, 255]);
        check_pixel(&partial_pixels, 20, 20, [12, 220, 44, 255]);
        let corner_off = ((7 * w + 5) * 4) as usize;
        check_pixel(
            &partial_pixels,
            5,
            7,
            [
                rgba[corner_off],
                rgba[corner_off + 1],
                rgba[corner_off + 2],
                255,
            ],
        );

        // Present the identical final RGBA buffer as a full-frame present on the same window
        // and verify bit-for-bit parity with the sparse-damage frame.
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            None,
        )
        .expect("reference full-frame present");
        let full_pixels = read_window_rgb(&win);
        assert_eq!(
            partial_pixels, full_pixels,
            "sparse 32x32 damage present on X11 must produce bit-for-bit identical displayed pixels to full-frame present"
        );
    }

    #[test]
    fn x11_shm_serial_rejects_stale_completion_after_backpressure_and_disables_without_xsync() {
        // Pure serial-arithmetic assertions (including unsigned wrap-around).
        assert!(!x11_shm_completion_releases_slot(None, 42));
        assert!(!x11_shm_completion_releases_slot(Some(105), 100));
        assert!(!x11_shm_completion_releases_slot(Some(105), 104));
        assert!(x11_shm_completion_releases_slot(Some(105), 105));
        assert!(!x11_shm_completion_releases_slot(Some(1), c_ulong::MAX));
        assert!(x11_shm_completion_releases_slot(Some(c_ulong::MAX), 0));

        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let (w, h) = (64u32, 64u32);
        let rgba = vec![128u8; (w * h * 4) as usize];
        let mut win =
            X11Window::open_with_options(0, w, h, &super::super::WindowOpenOptions::default())
                .expect("open X11 window under DISPLAY");

        // Warm both double-buffered MIT-SHM slots.
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            None,
        )
        .expect("slot 0 present");
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            None,
        )
        .expect("slot 1 present");
        assert!(win.uses_mit_shm(), "MIT-SHM must be active under Xvfb");

        // Simulate forced backpressure where both slots report future pending serials that have
        // not completed yet; pick_shm_slot must issue XSync, drain queued events, and release.
        let s0_seg = win.shm_bufs[0].as_ref().expect("slot 0").info.shmseg;
        let stale_serial = win.shm_bufs[0]
            .as_ref()
            .and_then(|s| s.pending_serial)
            .unwrap_or(10);
        win.shm_bufs[0].as_mut().expect("slot 0").pending_serial =
            Some(stale_serial.wrapping_add(10_000));
        win.shm_bufs[1].as_mut().expect("slot 1").pending_serial =
            Some(stale_serial.wrapping_add(10_001));
        let before_xsync = win.present_xsync_count;
        let chosen = win.pick_shm_slot();
        assert_eq!(
            win.present_xsync_count,
            before_xsync + 1,
            "forced backpressure must issue XSync and drain queued completion events"
        );
        assert!(
            win.shm_bufs[chosen]
                .as_ref()
                .expect("chosen slot")
                .pending_serial
                .is_none()
                && win.shm_bufs[1 - chosen]
                    .as_ref()
                    .expect("other slot")
                    .pending_serial
                    .is_none(),
            "both slots must be released after backpressure XSync + queued-event drain"
        );
        assert_eq!(
            unsafe { (win.fns.pending)(win.dpy) },
            0,
            "backpressure XSync path must drain queued Xlib events before returning"
        );

        // Submit a new upload on slot 0 and capture its fresh request serial.
        win.next_shm_slot = 0;
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            Some(&[[0, 0, 16, 16]]),
        )
        .expect("new upload on slot 0");
        let new_serial = win.shm_bufs[0]
            .as_ref()
            .expect("slot 0")
            .pending_serial
            .expect("slot 0 must record exact request serial");

        // Delivering an older stale XShmCompletionEvent MUST NOT release slot 0.
        win.handle_shm_completion_event(s0_seg, new_serial.wrapping_sub(1));
        assert_eq!(
            win.shm_bufs[0].as_ref().expect("slot 0").pending_serial,
            Some(new_serial),
            "stale completion event must never release a newer submission"
        );

        // Delivering the matching serial releases slot 0 cleanly.
        win.handle_shm_completion_event(s0_seg, new_serial);
        assert_eq!(
            win.shm_bufs[0].as_ref().expect("slot 0").pending_serial,
            None,
            "matching completion serial must release slot 0"
        );

        // P1-02: Missing XSync symbol must retire MIT-SHM and fall back to XPutImage cleanly.
        win.fns.sync = None;
        win.present_rgba8_damage_with_alpha(
            w,
            h,
            &rgba,
            super::super::CpuAlphaMode::Straight,
            Some(&[[0, 0, 16, 16]]),
        )
        .expect("present without XSync must succeed via XPutImage fallback");
        assert!(
            win.shm_disabled && !win.uses_mit_shm(),
            "MIT-SHM must be disabled whenever XSync is unavailable"
        );
    }

    #[test]
    fn x11_embedded_parent_move_only_configure_syncs_crtc_refresh_hz() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{
            ConfigureWindowAux, ConnectionExt, CreateWindowAux, WindowClass,
        };

        // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let (host, screen_num) = x11rb::connect(None).expect("connect x11rb host");
        let root = host.setup().roots[screen_num].root;
        let parent = host.generate_id().expect("alloc parent window id");
        host.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent,
            root,
            20,
            20,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create host parent")
        .check()
        .expect("sync create host parent");
        host.map_window(parent)
            .expect("map host parent")
            .check()
            .expect("sync map host parent");

        let mut win = X11Window::open_with_options(
            parent,
            100,
            100,
            &super::super::WindowOpenOptions::default(),
        )
        .expect("open embedded X11 window");

        // Configure two same-scale virtual CRTCs (60 Hz left half, 144 Hz right half of 640x480).
        win.xrandr_crtcs = vec![((0, 0, 320, 480), 60.0), ((320, 0, 320, 480), 144.0)];
        win.refresh_hz = 60.0;

        // Drain any initial startup events.
        let mut init_events = Vec::new();
        win.poll_events(&mut init_events);

        // Move the embedded parent window onto the 144 Hz CRTC WITHOUT changing its size.
        host.configure_window(parent, &ConfigureWindowAux::new().x(400).y(20))
            .expect("move parent window")
            .check()
            .expect("sync parent move");

        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            win.poll_events(&mut events);
            if events
                .iter()
                .any(|e| matches!(e, NativeEvent::DisplayMetricsChanged { .. }))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(
            win.refresh_hz, 144.0,
            "move-only embedded parent ConfigureNotify must update refresh_hz to active CRTC"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                NativeEvent::DisplayMetricsChanged { refresh_hz, .. }
                    if (*refresh_hz - 144.0).abs() < 0.05
            )),
            "expected DisplayMetricsChanged(144 Hz) on embedded parent move, got: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, NativeEvent::Resize(..))),
            "move-only parent configure must not emit a spurious Resize event: {events:?}"
        );

        // Reparenting the embedded window onto a parent on the 60 Hz CRTC must also update
        // refresh_hz and emit DisplayMetricsChanged via ReparentNotify.
        let parent_60 = host.generate_id().expect("alloc second parent window id");
        host.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent_60,
            root,
            20,
            20,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .expect("create second host parent")
        .check()
        .expect("sync create second host parent");
        host.map_window(parent_60)
            .expect("map second host parent")
            .check()
            .expect("sync map second host parent");
        host.reparent_window(win.win as u32, parent_60, 0, 0)
            .expect("reparent embedded window onto 60 Hz parent")
            .check()
            .expect("sync reparent");

        events.clear();
        let reparent_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < reparent_deadline {
            win.poll_events(&mut events);
            if events
                .iter()
                .any(|e| matches!(e, NativeEvent::DisplayMetricsChanged { .. }))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            win.refresh_hz, 60.0,
            "ReparentNotify onto 60 Hz parent must update refresh_hz to active CRTC"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                NativeEvent::DisplayMetricsChanged { refresh_hz, .. }
                    if (*refresh_hz - 60.0).abs() < 0.05
            )),
            "expected DisplayMetricsChanged(60 Hz) on ReparentNotify, got: {events:?}"
        );
    }
}
