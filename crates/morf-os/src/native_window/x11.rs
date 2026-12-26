//! Native Linux X11 window backend (`libX11.so.6`, `libXext.so.6` MIT-SHM, `libXrandr.so.2`).

#[cfg(not(target_pointer_width = "64"))]
compile_error!("morf-os X11 FFI requires a 64-bit LP64 target");

use super::linux_sys::{
    POLLERR, POLLHUP, POLLIN, PollFd, Ptr, WakeFd, dlclose, dlopen, dlsym, poll,
    poll_many_fds_detailed_with_disc, poll_two_fds, x11_keysym, x11_mods,
};
use super::{
    NativeButton, NativeButtons, NativeCursor, NativeEvent, NativeImeEvent, NativeInputQueue,
    NativeKey, NativeMods, RawSurfaceHandle, ResetReason, ScaleState, WindowError,
    apply_pointer_reset, rgba_to_bgra, x11_button,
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

macro_rules! sym {
    ($h:expr, $n:literal, $t:ty) => {{
        let p = unsafe { dlsym($h, concat!($n, "\0").as_ptr().cast()) };
        if p.is_null() {
            unsafe { dlclose($h) };
            return Err(WindowError::LibraryUnavailable($n));
        }
        unsafe { std::mem::transmute::<Ptr, $t>(p) }
    }};
}
macro_rules! opt_sym {
    ($h:expr, $n:literal, $t:ty) => {{
        let p = unsafe { dlsym($h, concat!($n, "\0").as_ptr().cast()) };
        if p.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<Ptr, $t>(p) })
        }
    }};
}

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

fn parse_xft_dpi(rm: *const c_char) -> f64 {
    if rm.is_null() {
        return 1.0;
    }
    let Ok(s) = unsafe { CStr::from_ptr(rm) }.to_str() else {
        return 1.0;
    };
    for line in s.lines() {
        if let Some(rest) = line.trim().strip_prefix("Xft.dpi:")
            && let Ok(dpi) = rest.trim().parse::<f64>()
            && dpi.is_finite()
            && dpi > 0.0
        {
            return (dpi / 96.0).clamp(0.25, 8.0);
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

unsafe extern "C" fn x11_ignore_error(_dpy: Ptr, _err: Ptr) -> c_int {
    0
}

fn query_xrandr_refresh_hz(dpy: Ptr, root: c_ulong) -> f64 {
    let lib = unsafe { dlopen(c"libXrandr.so.2".as_ptr(), 1) };
    if lib.is_null() {
        return 60.0;
    }
    let get_res_cur: Option<unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources> = opt_sym!(
        lib,
        "XRRGetScreenResourcesCurrent",
        unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources
    );
    let get_res: Option<unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources> = opt_sym!(
        lib,
        "XRRGetScreenResources",
        unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources
    );
    let free_res: Option<unsafe extern "C" fn(*mut XrrScreenResources)> = opt_sym!(
        lib,
        "XRRFreeScreenResources",
        unsafe extern "C" fn(*mut XrrScreenResources)
    );
    let get_crtc: Option<
        unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo,
    > = opt_sym!(
        lib,
        "XRRGetCrtcInfo",
        unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo
    );
    let free_crtc: Option<unsafe extern "C" fn(*mut XrrCrtcInfo)> = opt_sym!(
        lib,
        "XRRFreeCrtcInfo",
        unsafe extern "C" fn(*mut XrrCrtcInfo)
    );
    let mut hz = 60.0;
    if let (Some(fr), Some(gc), Some(fc)) = (free_res, get_crtc, free_crtc) {
        let res = get_res_cur.map_or(null_mut(), |f| unsafe { f(dpy, root) });
        let res = if res.is_null() {
            get_res.map_or(null_mut(), |f| unsafe { f(dpy, root) })
        } else {
            res
        };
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
                'outer: for &crtc in crtcs {
                    let ci = gc(dpy, res, crtc);
                    if !ci.is_null() {
                        let (mode_id, active) = (
                            (*ci).mode,
                            (*ci).mode != 0 && (*ci).width > 0 && (*ci).height > 0,
                        );
                        fc(ci);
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
                                hz = rate;
                                break 'outer;
                            }
                        }
                    }
                }
                fr(res);
            }
        }
    }
    hz
}

struct X11Monitor {
    name: String,
    rect: (i32, i32, u32, u32),
    primary: bool,
}
fn query_xrandr_monitors(dpy: Ptr, root: c_ulong) -> Vec<X11Monitor> {
    let mut out = Vec::new();
    let lib = unsafe { dlopen(c"libXrandr.so.2".as_ptr(), 1) };
    if lib.is_null() {
        return out;
    }
    let get_res_cur = opt_sym!(
        lib,
        "XRRGetScreenResourcesCurrent",
        unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources
    );
    let get_res = opt_sym!(
        lib,
        "XRRGetScreenResources",
        unsafe extern "C" fn(Ptr, c_ulong) -> *mut XrrScreenResources
    );
    let free_res = opt_sym!(
        lib,
        "XRRFreeScreenResources",
        unsafe extern "C" fn(*mut XrrScreenResources)
    );
    let get_out = opt_sym!(
        lib,
        "XRRGetOutputInfo",
        unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrOutputInfo
    );
    let free_out = opt_sym!(
        lib,
        "XRRFreeOutputInfo",
        unsafe extern "C" fn(*mut XrrOutputInfo)
    );
    let get_crtc = opt_sym!(
        lib,
        "XRRGetCrtcInfo",
        unsafe extern "C" fn(Ptr, *mut XrrScreenResources, c_ulong) -> *mut XrrCrtcInfo
    );
    let free_crtc = opt_sym!(
        lib,
        "XRRFreeCrtcInfo",
        unsafe extern "C" fn(*mut XrrCrtcInfo)
    );
    let get_primary = opt_sym!(
        lib,
        "XRRGetOutputPrimary",
        unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong
    );
    let (Some(fr), Some(go), Some(fo), Some(gc), Some(fc)) =
        (free_res, get_out, free_out, get_crtc, free_crtc)
    else {
        return out;
    };
    let res = get_res_cur.map_or(null_mut(), |f| unsafe { f(dpy, root) });
    let res = if res.is_null() {
        get_res.map_or(null_mut(), |f| unsafe { f(dpy, root) })
    } else {
        res
    };
    if res.is_null() {
        return out;
    }
    let primary = get_primary.map_or(0, |f| unsafe { f(dpy, root) });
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
                let ci = gc(dpy, res, (*oi).crtc);
                if !ci.is_null() {
                    if (*ci).width > 0 && (*ci).height > 0 {
                        out.push(X11Monitor {
                            name,
                            rect: ((*ci).x, (*ci).y, (*ci).width, (*ci).height),
                            primary: oid == primary,
                        });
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

pub(super) fn dock_outputs() -> Vec<String> {
    if std::env::var_os("DISPLAY").is_none() {
        return Vec::new();
    }
    let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 1) };
    if lib.is_null() {
        return Vec::new();
    }
    let run = || -> Result<Vec<String>, WindowError> {
        let open_dpy = sym!(
            lib,
            "XOpenDisplay",
            unsafe extern "C" fn(*const c_char) -> Ptr
        );
        let default_root = sym!(
            lib,
            "XDefaultRootWindow",
            unsafe extern "C" fn(Ptr) -> c_ulong
        );
        let close_dpy = sym!(lib, "XCloseDisplay", unsafe extern "C" fn(Ptr) -> c_int);
        let dpy = unsafe { open_dpy(null()) };
        if dpy.is_null() {
            unsafe { dlclose(lib) };
            return Ok(Vec::new());
        }
        let root = unsafe { default_root(dpy) };
        let mut names = Vec::new();
        for m in query_xrandr_monitors(dpy, root) {
            if !m.name.is_empty() && !names.contains(&m.name) {
                names.push(m.name);
            }
        }
        unsafe {
            close_dpy(dpy);
            dlclose(lib);
        }
        Ok(names)
    };
    run().unwrap_or_default()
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
) -> Option<String> {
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
    pub(super) fn finish(self) -> Option<String> {
        decode_x11_clipboard_bytes(self.actual_type?, 8, &self.buf, self.atoms)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XcbVoidCookie {
    sequence: u32,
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

/// Process-wide cached `libX11-xcb` / `libxcb` / `libxcb-shm` symbol table.
///
/// Loaded once via `OnceLock` so repeated X11 window opens never increment `dlopen` refcounts.
struct XcbFns {
    get_conn: unsafe extern "C" fn(Ptr) -> Ptr,
    request_check: unsafe extern "C" fn(Ptr, XcbVoidCookie) -> Ptr,
    generate_id: unsafe extern "C" fn(Ptr) -> u32,
    change_property_checked:
        unsafe extern "C" fn(Ptr, u8, u32, u32, u32, u8, u32, *const c_void) -> XcbVoidCookie,
    delete_property_checked: unsafe extern "C" fn(Ptr, u32, u32) -> XcbVoidCookie,
    change_window_attributes_checked:
        unsafe extern "C" fn(Ptr, u32, u32, *const c_void) -> XcbVoidCookie,
    send_event_checked: unsafe extern "C" fn(Ptr, u8, u32, u32, *const c_char) -> XcbVoidCookie,
    set_input_focus_checked: unsafe extern "C" fn(Ptr, u8, u32, u32) -> XcbVoidCookie,
    get_property: unsafe extern "C" fn(Ptr, u8, u32, u32, u32, u32, u32) -> XcbGetPropertyCookie,
    get_property_reply:
        unsafe extern "C" fn(Ptr, XcbGetPropertyCookie, *mut Ptr) -> *mut XcbGetPropertyReply,
    get_property_value: unsafe extern "C" fn(*const XcbGetPropertyReply) -> *const c_void,
    shm_attach_checked: Option<unsafe extern "C" fn(Ptr, u32, u32, u8) -> XcbVoidCookie>,
    shm_detach_checked: Option<unsafe extern "C" fn(Ptr, u32) -> XcbVoidCookie>,
}

impl XcbFns {
    fn load() -> Option<Self> {
        let x11_xcb = unsafe { dlopen(c"libX11-xcb.so.1".as_ptr(), 1) };
        if x11_xcb.is_null() {
            return None;
        }
        let get_conn = opt_sym!(
            x11_xcb,
            "XGetXCBConnection",
            unsafe extern "C" fn(Ptr) -> Ptr
        )?;
        let xcb = unsafe { dlopen(c"libxcb.so.1".as_ptr(), 1) };
        if xcb.is_null() {
            return None;
        }
        let xcb_shm = unsafe { dlopen(c"libxcb-shm.so.0".as_ptr(), 1) };
        let (shm_attach_checked, shm_detach_checked) = if xcb_shm.is_null() {
            (None, None)
        } else {
            (
                opt_sym!(
                    xcb_shm,
                    "xcb_shm_attach_checked",
                    unsafe extern "C" fn(Ptr, u32, u32, u8) -> XcbVoidCookie
                ),
                opt_sym!(
                    xcb_shm,
                    "xcb_shm_detach_checked",
                    unsafe extern "C" fn(Ptr, u32) -> XcbVoidCookie
                ),
            )
        };
        Some(Self {
            get_conn,
            request_check: opt_sym!(
                xcb,
                "xcb_request_check",
                unsafe extern "C" fn(Ptr, XcbVoidCookie) -> Ptr
            )?,
            generate_id: opt_sym!(xcb, "xcb_generate_id", unsafe extern "C" fn(Ptr) -> u32)?,
            change_property_checked: opt_sym!(
                xcb,
                "xcb_change_property_checked",
                unsafe extern "C" fn(
                    Ptr,
                    u8,
                    u32,
                    u32,
                    u32,
                    u8,
                    u32,
                    *const c_void,
                ) -> XcbVoidCookie
            )?,
            delete_property_checked: opt_sym!(
                xcb,
                "xcb_delete_property_checked",
                unsafe extern "C" fn(Ptr, u32, u32) -> XcbVoidCookie
            )?,
            change_window_attributes_checked: opt_sym!(
                xcb,
                "xcb_change_window_attributes_checked",
                unsafe extern "C" fn(Ptr, u32, u32, *const c_void) -> XcbVoidCookie
            )?,
            send_event_checked: opt_sym!(
                xcb,
                "xcb_send_event_checked",
                unsafe extern "C" fn(Ptr, u8, u32, u32, *const c_char) -> XcbVoidCookie
            )?,
            set_input_focus_checked: opt_sym!(
                xcb,
                "xcb_set_input_focus_checked",
                unsafe extern "C" fn(Ptr, u8, u32, u32) -> XcbVoidCookie
            )?,
            get_property: opt_sym!(
                xcb,
                "xcb_get_property",
                unsafe extern "C" fn(Ptr, u8, u32, u32, u32, u32, u32) -> XcbGetPropertyCookie
            )?,
            get_property_reply: opt_sym!(
                xcb,
                "xcb_get_property_reply",
                unsafe extern "C" fn(
                    Ptr,
                    XcbGetPropertyCookie,
                    *mut Ptr,
                ) -> *mut XcbGetPropertyReply
            )?,
            get_property_value: opt_sym!(
                xcb,
                "xcb_get_property_value",
                unsafe extern "C" fn(*const XcbGetPropertyReply) -> *const c_void
            )?,
            shm_attach_checked,
            shm_detach_checked,
        })
    }
}

static XCB_FNS: std::sync::OnceLock<Option<XcbFns>> = std::sync::OnceLock::new();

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
    fn load(dpy: Ptr) -> Option<Self> {
        let fns = XCB_FNS.get_or_init(XcbFns::load).as_ref()?;
        let conn = unsafe { (fns.get_conn)(dpy) };
        if conn.is_null() {
            return None;
        }
        Some(Self { conn, fns })
    }

    fn check(&self, cookie: XcbVoidCookie) -> bool {
        let err = unsafe { (self.fns.request_check)(self.conn, cookie) };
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
            (self.fns.change_property_checked)(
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
            (self.fns.change_property_checked)(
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
            (self.fns.send_event_checked)(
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
            unsafe { (self.fns.set_input_focus_checked)(self.conn, revert_to, focus, time) };
        self.check(cookie)
    }

    fn delete_property_checked(&self, window: u32, property: u32) -> bool {
        let cookie = unsafe { (self.fns.delete_property_checked)(self.conn, window, property) };
        self.check(cookie)
    }

    fn select_input_checked(&self, window: u32, event_mask: u32) -> bool {
        const XCB_CW_EVENT_MASK: u32 = 1 << 11;
        let values = [event_mask];
        // SAFETY: `self.conn` is a live XCB connection and `values` holds 1 `u32` for `XCB_CW_EVENT_MASK`.
        let cookie = unsafe {
            (self.fns.change_window_attributes_checked)(
                self.conn,
                window,
                XCB_CW_EVENT_MASK,
                values.as_ptr().cast(),
            )
        };
        self.check(cookie)
    }

    fn has_property(&self, window: u32, property: u32) -> bool {
        let cookie = unsafe { (self.fns.get_property)(self.conn, 0, window, property, 0, 0, 4) };
        let mut err: Ptr = null_mut();
        let reply = unsafe { (self.fns.get_property_reply)(self.conn, cookie, &raw mut err) };
        if !err.is_null() {
            unsafe { free(err) };
        }
        if reply.is_null() {
            return false;
        }
        let present = unsafe {
            let r = &*reply;
            r.ty != 0 && r.value_len > 0
        };
        unsafe { free(reply.cast()) };
        present
    }

    fn get_property_u32_vec(
        &self,
        window: u32,
        property: u32,
        ty: u32,
        long_length: u32,
    ) -> Option<Vec<u32>> {
        let cookie =
            unsafe { (self.fns.get_property)(self.conn, 0, window, property, ty, 0, long_length) };
        let mut err: Ptr = null_mut();
        let reply = unsafe { (self.fns.get_property_reply)(self.conn, cookie, &raw mut err) };
        if !err.is_null() {
            unsafe { free(err) };
        }
        if reply.is_null() {
            return None;
        }
        let result = unsafe {
            let r = &*reply;
            if r.ty == ty && r.format == 32 && r.value_len > 0 {
                let ptr = (self.fns.get_property_value)(reply).cast::<u32>();
                if ptr.is_null() {
                    None
                } else {
                    Some(std::slice::from_raw_parts(ptr, r.value_len as usize).to_vec())
                }
            } else {
                None
            }
        };
        unsafe { free(reply.cast()) };
        result
    }

    fn shm_attach_checked(&self, shmid: u32, read_only: bool) -> Option<u32> {
        let attach = self.fns.shm_attach_checked?;
        let seg = unsafe { (self.fns.generate_id)(self.conn) };
        if seg == 0 {
            return None;
        }
        let cookie = unsafe { attach(self.conn, seg, shmid, u8::from(read_only)) };
        self.check(cookie).then_some(seg)
    }

    fn shm_detach_checked(&self, seg: u32) -> bool {
        let Some(detach) = self.fns.shm_detach_checked else {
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

struct XShmFns {
    create_image: unsafe extern "C" fn(
        Ptr,
        Ptr,
        c_uint,
        c_int,
        *mut c_char,
        *mut XShmSegmentInfo,
        c_uint,
        c_uint,
    ) -> *mut XImage,
    put_image: unsafe extern "C" fn(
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
    ) -> c_int,
}

impl XShmFns {
    fn load(dpy: Ptr) -> Option<Self> {
        // Never dlclose libXext after registering extension hooks on `dpy`.
        let lib = unsafe { dlopen(c"libXext.so.6".as_ptr(), 1) };
        if lib.is_null() {
            return None;
        }
        let query = opt_sym!(
            lib,
            "XShmQueryExtension",
            unsafe extern "C" fn(Ptr) -> c_int
        )?;
        if unsafe { query(dpy) } == 0 {
            return None;
        }
        Some(Self {
            create_image: opt_sym!(
                lib,
                "XShmCreateImage",
                unsafe extern "C" fn(
                    Ptr,
                    Ptr,
                    c_uint,
                    c_int,
                    *mut c_char,
                    *mut XShmSegmentInfo,
                    c_uint,
                    c_uint,
                ) -> *mut XImage
            )?,
            put_image: opt_sym!(
                lib,
                "XShmPutImage",
                unsafe extern "C" fn(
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
                ) -> c_int
            )?,
        })
    }
}

struct XShmBuffer {
    image: *mut XImage,
    info: Box<XShmSegmentInfo>,
    width: u32,
    height: u32,
    size: usize,
    attached: bool,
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
        matches!(ks, 0xFFE1..=0xFFEE)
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

pub(super) struct X11Window {
    lib: Ptr,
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
    /// The host sizes this window itself; parent and echoed geometry events are stale by then.
    host_sized: bool,
    cur_w: u32,
    cur_h: u32,
    wake: Arc<WakeFd>,
    bgra: Vec<u8>,
    clipboard: Option<String>,
    atom_clipboard: c_ulong,
    atom_utf8: c_ulong,
    atom_text_plain_utf8: c_ulong,
    atom_incr: c_ulong,
    atom_targets: c_ulong,
    atom_atom: c_ulong,
    atom_prop: c_ulong,
    atom_rm: c_ulong,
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
    standalone: bool,
    resizable: bool,
    maximizable: bool,
    resize_limits: super::WindowResizeLimits,
    dock_monitor_rect: (i32, i32, u32, u32),
    dock_root_size: (u32, u32),
    pending_dock_resize: Option<(u32, u32)>,
    xdnd: [c_ulong; 10],
    xdnd_extra_uris: [c_ulong; 4],
    xdnd_proxy_atom: c_ulong,
    xdnd_proxy_win: c_ulong,
    xdnd_proxy_owner: c_ulong,
    xdnd_proxy_set_aware: bool,
    xdnd_src: c_ulong,
    xdnd_offer_atom: c_ulong,
    xdnd_entered: bool,
    xdnd_cached_paths: Vec<String>,
    xdnd_peeked: bool,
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
    // MIT-SHM state
    shm_fns: Option<XShmFns>,
    shm_buf: Option<XShmBuffer>,
    shm_disabled: bool,
    // XIM/XIC IME state
    xim: Ptr,
    xic: Ptr,
    ime_state: *mut X11ImeState,
    // Resolved libX11 symbols
    pending: unsafe extern "C" fn(Ptr) -> c_int,
    next_event: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    peek_event: Option<unsafe extern "C" fn(Ptr, Ptr) -> c_int>,
    create_image: unsafe extern "C" fn(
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
    ) -> *mut XImage,
    put_image: unsafe extern "C" fn(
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
    ) -> c_int,
    flush: unsafe extern "C" fn(Ptr) -> c_int,
    resize_win: unsafe extern "C" fn(Ptr, c_ulong, c_uint, c_uint) -> c_int,
    move_resize_win:
        Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int>,
    map_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int,
    unmap_win: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
    free_gc: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    destroy_win: unsafe extern "C" fn(Ptr, c_ulong) -> c_int,
    close_dpy: unsafe extern "C" fn(Ptr) -> c_int,
    connection_number: unsafe extern "C" fn(Ptr) -> c_int,
    get_attrs: Option<unsafe extern "C" fn(Ptr, c_ulong, *mut XWindowAttributes) -> c_int>,
    lookup_string:
        Option<unsafe extern "C" fn(Ptr, *mut c_char, c_int, *mut c_ulong, Ptr) -> c_int>,
    utf8_lookup_string: Option<Xutf8LookupStringFn>,
    filter_event: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
    set_ic_focus: Option<unsafe extern "C" fn(Ptr)>,
    unset_ic_focus: Option<unsafe extern "C" fn(Ptr)>,
    reset_ic: Option<unsafe extern "C" fn(Ptr) -> *mut c_char>,
    destroy_ic: Option<unsafe extern "C" fn(Ptr)>,
    close_im: Option<unsafe extern "C" fn(Ptr) -> c_int>,
    set_ic_values: Option<XSetIcValuesFn>,
    va_create_nested_list: Option<XVaCreateNestedListFn>,
    set_wm_normal_hints: Option<unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints)>,
    get_wm_normal_hints:
        Option<unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints, *mut c_long) -> c_int>,
    set_input_focus: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_ulong) -> c_int>,
    set_error_handler: Option<unsafe extern "C" fn(XErrorHandler) -> XErrorHandler>,
    sync: Option<unsafe extern "C" fn(Ptr, c_int) -> c_int>,
    set_sel_owner: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong) -> c_int>,
    get_sel_owner: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong>,
    convert_sel:
        Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int>,
    change_prop: Option<
        unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *const u8,
            c_int,
        ) -> c_int,
    >,
    delete_prop: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int>,
    get_win_prop: Option<XGetWindowPropertyFn>,
    xfree: Option<unsafe extern "C" fn(Ptr) -> c_int>,
    send_event: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, c_long, Ptr) -> c_int>,
    check_typed_win_event: Option<unsafe extern "C" fn(Ptr, c_ulong, c_int, Ptr) -> c_int>,
    keysym_to_keycode: Option<unsafe extern "C" fn(Ptr, c_ulong) -> u8>,
    rm_string: Option<unsafe extern "C" fn(Ptr) -> *const c_char>,
    translate_coords: Option<
        unsafe extern "C" fn(
            Ptr,
            c_ulong,
            c_ulong,
            c_int,
            c_int,
            *mut c_int,
            *mut c_int,
            *mut c_ulong,
        ) -> c_int,
    >,
    create_font_cursor: Option<unsafe extern "C" fn(Ptr, c_uint) -> c_ulong>,
    define_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int>,
    undefine_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
    free_cursor: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
    ungrab_pointer: Option<unsafe extern "C" fn(Ptr, c_ulong) -> c_int>,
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
    pub(super) fn open_with_options(
        parent_xid: u32,
        w: u32,
        h: u32,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        let is_standalone = parent_xid == 0
            && options.dock.is_none()
            && options.kind == super::TopLevelKind::Standalone;
        let mut win = Self::open_inner(
            parent_xid,
            (0, 0),
            w,
            h,
            parent_xid == 0 && options.backdrop >= crate::Backdrop::Translucent,
            options.dock.as_ref(),
            is_standalone,
        )?;
        win.standalone = is_standalone;
        win.resizable = options.resizable;
        win.maximizable = options.maximizable;
        win.resize_limits = options.limits;
        if parent_xid == 0 && options.backdrop != crate::Backdrop::Opaque {
            let _ = win.set_backdrop(options.backdrop);
        }
        if is_standalone {
            win.set_background_black();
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
                && let Some(cp) = self.change_prop
            {
                unsafe { cp(self.dpy, self.win, blur, 6, 32, 0, null(), 0) };
            } else if granted != crate::Backdrop::Frosted
                && let Some(dp) = self.delete_prop
            {
                unsafe { dp(self.dpy, self.win, blur) };
            }
            unsafe { (self.flush)(self.dpy) };
        }
        self.granted_backdrop = granted;
        granted
    }

    fn init_xim(
        lib: Ptr,
        dpy: Ptr,
        win: c_ulong,
        xfree: Option<unsafe extern "C" fn(Ptr) -> c_int>,
        ime_state: *mut X11ImeState,
    ) -> (Ptr, Ptr) {
        let open_im = opt_sym!(
            lib,
            "XOpenIM",
            unsafe extern "C" fn(Ptr, Ptr, *mut c_char, *mut c_char) -> Ptr
        );
        let create_ic = opt_sym!(lib, "XCreateIC", XCreateIcFn);
        let get_im_values = opt_sym!(
            lib,
            "XGetIMValues",
            unsafe extern "C" fn(Ptr, ...) -> *mut c_char
        );
        let va_list = opt_sym!(lib, "XVaCreateNestedList", XVaCreateNestedListFn);
        let (Some(open_im), Some(create_ic)) = (open_im, create_ic) else {
            return (null_mut(), null_mut());
        };
        let xim = unsafe { open_im(dpy, null_mut(), null_mut(), null_mut()) };
        if xim.is_null() {
            return (null_mut(), null_mut());
        }

        let mut callback_style: Option<c_ulong> = None;
        if let Some(giv) = get_im_values {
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
                    if let Some(xf) = xfree {
                        xf(styles.cast());
                    }
                }
            }
        }

        let mut xic = null_mut();
        if let Some(style) = callback_style
            && let Some(va) = va_list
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
                if let Some(xf) = xfree {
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

    fn open_inner(
        parent_xid: u32,
        mut pos: (i32, i32),
        mut w: u32,
        mut h: u32,
        argb32: bool,
        dock: Option<&crate::shell::DockOptions>,
        logical_size: bool,
    ) -> Result<Self, WindowError> {
        let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 1) };
        if lib.is_null() {
            return Err(WindowError::LibraryUnavailable("libX11.so.6"));
        }
        let (open_dpy, default_root, default_screen) = (
            sym!(
                lib,
                "XOpenDisplay",
                unsafe extern "C" fn(*const c_char) -> Ptr
            ),
            sym!(
                lib,
                "XDefaultRootWindow",
                unsafe extern "C" fn(Ptr) -> c_ulong
            ),
            sym!(lib, "XDefaultScreen", unsafe extern "C" fn(Ptr) -> c_int),
        );
        let (default_depth, default_visual) = (
            sym!(
                lib,
                "XDefaultDepth",
                unsafe extern "C" fn(Ptr, c_int) -> c_int
            ),
            sym!(
                lib,
                "XDefaultVisual",
                unsafe extern "C" fn(Ptr, c_int) -> Ptr
            ),
        );
        let create_win = sym!(
            lib,
            "XCreateSimpleWindow",
            unsafe extern "C" fn(
                Ptr,
                c_ulong,
                c_int,
                c_int,
                c_uint,
                c_uint,
                c_uint,
                c_ulong,
                c_ulong,
            ) -> c_ulong
        );
        let create_window = opt_sym!(
            lib,
            "XCreateWindow",
            unsafe extern "C" fn(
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
            ) -> c_ulong
        );
        let match_visual = opt_sym!(
            lib,
            "XMatchVisualInfo",
            unsafe extern "C" fn(Ptr, c_int, c_int, c_int, *mut XVisualInfo) -> c_int
        );
        let create_cmap = opt_sym!(
            lib,
            "XCreateColormap",
            unsafe extern "C" fn(Ptr, c_ulong, Ptr, c_int) -> c_ulong
        );
        let free_cmap = opt_sym!(
            lib,
            "XFreeColormap",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );
        let (select_input, map_win, create_gc, free_gc) = (
            sym!(
                lib,
                "XSelectInput",
                unsafe extern "C" fn(Ptr, c_ulong, c_long) -> c_int
            ),
            sym!(
                lib,
                "XMapWindow",
                unsafe extern "C" fn(Ptr, c_ulong) -> c_int
            ),
            sym!(
                lib,
                "XCreateGC",
                unsafe extern "C" fn(Ptr, c_ulong, c_ulong, Ptr) -> Ptr
            ),
            sym!(lib, "XFreeGC", unsafe extern "C" fn(Ptr, Ptr) -> c_int),
        );
        let unmap_win = opt_sym!(
            lib,
            "XUnmapWindow",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );
        let (pending, next_event, flush) = (
            sym!(lib, "XPending", unsafe extern "C" fn(Ptr) -> c_int),
            sym!(lib, "XNextEvent", unsafe extern "C" fn(Ptr, Ptr) -> c_int),
            sym!(lib, "XFlush", unsafe extern "C" fn(Ptr) -> c_int),
        );
        let peek_event = opt_sym!(lib, "XPeekEvent", unsafe extern "C" fn(Ptr, Ptr) -> c_int);
        let create_image = sym!(
            lib,
            "XCreateImage",
            unsafe extern "C" fn(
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
            ) -> *mut XImage
        );
        let put_image = sym!(
            lib,
            "XPutImage",
            unsafe extern "C" fn(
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
            ) -> c_int
        );
        let (resize_win, destroy_win, close_dpy, connection_number) = (
            sym!(
                lib,
                "XResizeWindow",
                unsafe extern "C" fn(Ptr, c_ulong, c_uint, c_uint) -> c_int
            ),
            sym!(
                lib,
                "XDestroyWindow",
                unsafe extern "C" fn(Ptr, c_ulong) -> c_int
            ),
            sym!(lib, "XCloseDisplay", unsafe extern "C" fn(Ptr) -> c_int),
            sym!(lib, "XConnectionNumber", unsafe extern "C" fn(Ptr) -> c_int),
        );
        let move_resize_win = opt_sym!(
            lib,
            "XMoveResizeWindow",
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int
        );
        let get_attrs = opt_sym!(
            lib,
            "XGetWindowAttributes",
            unsafe extern "C" fn(Ptr, c_ulong, *mut XWindowAttributes) -> c_int
        );
        let change_attrs = opt_sym!(
            lib,
            "XChangeWindowAttributes",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, *mut XSetWindowAttributes) -> c_int
        );
        let rm_string = opt_sym!(
            lib,
            "XResourceManagerString",
            unsafe extern "C" fn(Ptr) -> *const c_char
        );
        let lookup_string = opt_sym!(
            lib,
            "XLookupString",
            unsafe extern "C" fn(Ptr, *mut c_char, c_int, *mut c_ulong, Ptr) -> c_int
        );
        let utf8_lookup_string = opt_sym!(lib, "Xutf8LookupString", Xutf8LookupStringFn);
        let filter_event = opt_sym!(
            lib,
            "XFilterEvent",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );
        let set_ic_focus = opt_sym!(lib, "XSetICFocus", unsafe extern "C" fn(Ptr));
        let unset_ic_focus = opt_sym!(lib, "XUnsetICFocus", unsafe extern "C" fn(Ptr));
        let reset_ic = opt_sym!(
            lib,
            "Xutf8ResetIC",
            unsafe extern "C" fn(Ptr) -> *mut c_char
        )
        .or_else(|| opt_sym!(lib, "XmbResetIC", unsafe extern "C" fn(Ptr) -> *mut c_char));
        let destroy_ic = opt_sym!(lib, "XDestroyIC", unsafe extern "C" fn(Ptr));
        let close_im = opt_sym!(lib, "XCloseIM", unsafe extern "C" fn(Ptr) -> c_int);
        let set_ic_values = opt_sym!(lib, "XSetICValues", XSetIcValuesFn);
        let va_create_nested_list = opt_sym!(lib, "XVaCreateNestedList", XVaCreateNestedListFn);
        let set_wm_normal_hints = opt_sym!(
            lib,
            "XSetWMNormalHints",
            unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints)
        );
        let get_wm_normal_hints = opt_sym!(
            lib,
            "XGetWMNormalHints",
            unsafe extern "C" fn(Ptr, c_ulong, *mut XSizeHints, *mut c_long) -> c_int
        );
        let set_input_focus = opt_sym!(
            lib,
            "XSetInputFocus",
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_ulong) -> c_int
        );
        let set_error_handler = opt_sym!(
            lib,
            "XSetErrorHandler",
            unsafe extern "C" fn(XErrorHandler) -> XErrorHandler
        );
        let sync = opt_sym!(lib, "XSync", unsafe extern "C" fn(Ptr, c_int) -> c_int);
        let intern_atom = opt_sym!(
            lib,
            "XInternAtom",
            unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_ulong
        );
        let set_sel_owner = opt_sym!(
            lib,
            "XSetSelectionOwner",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong) -> c_int
        );
        let get_sel_owner = opt_sym!(
            lib,
            "XGetSelectionOwner",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_ulong
        );
        let convert_sel = opt_sym!(
            lib,
            "XConvertSelection",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong, c_ulong, c_ulong, c_ulong) -> c_int
        );
        let change_prop = opt_sym!(
            lib,
            "XChangeProperty",
            unsafe extern "C" fn(
                Ptr,
                c_ulong,
                c_ulong,
                c_ulong,
                c_int,
                c_int,
                *const u8,
                c_int,
            ) -> c_int
        );
        let delete_prop = opt_sym!(
            lib,
            "XDeleteProperty",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int
        );
        let get_win_prop = opt_sym!(lib, "XGetWindowProperty", XGetWindowPropertyFn);
        let xfree = opt_sym!(lib, "XFree", unsafe extern "C" fn(Ptr) -> c_int);
        let send_event = opt_sym!(
            lib,
            "XSendEvent",
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_long, Ptr) -> c_int
        );
        let check_typed_win_event = opt_sym!(
            lib,
            "XCheckTypedWindowEvent",
            unsafe extern "C" fn(Ptr, c_ulong, c_int, Ptr) -> c_int
        );
        let keysym_to_keycode = opt_sym!(
            lib,
            "XKeysymToKeycode",
            unsafe extern "C" fn(Ptr, c_ulong) -> u8
        );
        let translate_coords = opt_sym!(
            lib,
            "XTranslateCoordinates",
            unsafe extern "C" fn(
                Ptr,
                c_ulong,
                c_ulong,
                c_int,
                c_int,
                *mut c_int,
                *mut c_int,
                *mut c_ulong,
            ) -> c_int
        );
        let create_font_cursor = opt_sym!(
            lib,
            "XCreateFontCursor",
            unsafe extern "C" fn(Ptr, c_uint) -> c_ulong
        );
        let define_cursor = opt_sym!(
            lib,
            "XDefineCursor",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int
        );
        let undefine_cursor = opt_sym!(
            lib,
            "XUndefineCursor",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );
        let free_cursor = opt_sym!(
            lib,
            "XFreeCursor",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );
        let ungrab_pointer = opt_sym!(
            lib,
            "XUngrabPointer",
            unsafe extern "C" fn(Ptr, c_ulong) -> c_int
        );

        let dpy = unsafe { open_dpy(null()) };
        if dpy.is_null() {
            unsafe { dlclose(lib) };
            return Err(WindowError::DisplayOpenFailed);
        }
        let screen = unsafe { default_screen(dpy) };
        let (mut depth, mut visual, mut colormap) = (
            c_uint::try_from(unsafe { default_depth(dpy, screen) }).unwrap_or(24),
            unsafe { default_visual(dpy, screen) },
            0 as c_ulong,
        );
        let parent = c_ulong::from(parent_xid);
        let os_dpi = if parent != 0 {
            1.0
        } else {
            rm_string.map_or(1.0, |f| parse_xft_dpi(unsafe { f(dpy) }))
        };
        let scale = os_dpi;
        if parent == 0 && logical_size {
            w = (f64::from(w) * scale).round().max(1.0) as u32;
            h = (f64::from(h) * scale).round().max(1.0) as u32;
        }
        let root_win = unsafe { default_root(dpy) };
        let refresh_hz = query_xrandr_refresh_hz(dpy, root_win);
        let intern =
            |name: &[u8]| intern_atom.map_or(0, |f| unsafe { f(dpy, name.as_ptr().cast(), 0) });
        let (
            atom_clipboard,
            atom_utf8,
            atom_text_plain_utf8,
            atom_incr,
            atom_targets,
            atom_atom,
            atom_prop,
            atom_rm,
        ) = (
            intern(b"CLIPBOARD\0"),
            intern(b"UTF8_STRING\0"),
            intern(b"text/plain;charset=utf-8\0"),
            intern(b"INCR\0"),
            intern(b"TARGETS\0"),
            intern(b"ATOM\0"),
            intern(b"MORF_CLIPBOARD\0"),
            intern(b"RESOURCE_MANAGER\0"),
        );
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
        let xdnd = [
            intern(b"XdndAware\0"),
            intern(b"XdndEnter\0"),
            intern(b"XdndPosition\0"),
            intern(b"XdndLeave\0"),
            intern(b"XdndDrop\0"),
            intern(b"XdndStatus\0"),
            intern(b"XdndFinished\0"),
            intern(b"XdndSelection\0"),
            intern(b"XdndActionCopy\0"),
            intern(b"text/uri-list\0"),
        ];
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
            if let Some(ga) = get_attrs {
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
                get_win_prop,
                xfree,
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
            if let Some(ga) = get_attrs {
                let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
                if unsafe { ga(dpy, parent, &mut attrs) } != 0 {
                    if attrs.width > 0 && attrs.height > 0 {
                        (w, h) = (attrs.width as u32, attrs.height as u32);
                    }
                    parent_depth_visual = Some((attrs.depth, attrs.visual));
                }
            }
            parent
        } else {
            root_win
        };
        let cm_name = format!("_NET_WM_CM_S{screen}\0");
        let cm_atom = intern(cm_name.as_bytes());
        let has_cm =
            cm_atom != 0 && get_sel_owner.is_some_and(|gso| unsafe { gso(dpy, cm_atom) } != 0);
        let want_argb32 = x11_want_argb32(parent, argb32, has_cm);
        let win = if parent != 0 {
            match select_embedded_visual_policy(parent_depth_visual) {
                EmbeddedVisualPolicy::InheritParent {
                    depth: parent_depth,
                    visual: parent_visual,
                } => {
                    depth = parent_depth;
                    visual = parent_visual;
                    unsafe { create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0) }
                }
                EmbeddedVisualPolicy::Explicit24BitTrueColor => {
                    let target_visual = match_visual
                        .and_then(|mv| {
                            let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                            (unsafe { mv(dpy, screen, 24, 4, &mut vi) } != 0
                                && !vi.visual.is_null())
                            .then_some(vi.visual)
                        })
                        .or_else(|| (depth == 24 && !visual.is_null()).then_some(visual));
                    let fallback_simple = |depth: &mut c_uint, visual: &mut Ptr| -> c_ulong {
                        if let Some((p_depth, p_visual)) = parent_depth_visual {
                            if p_depth > 0 {
                                *depth = p_depth as c_uint;
                            }
                            if !p_visual.is_null() {
                                *visual = p_visual;
                            }
                        }
                        unsafe { create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0) }
                    };
                    if let (Some(cw), Some(cc), Some(tv)) =
                        (create_window, create_cmap, target_visual)
                    {
                        let cmap = unsafe { cc(dpy, root_win, tv, 0) };
                        if cmap != 0 {
                            colormap = cmap;
                            (depth, visual) = (24, tv);
                            let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
                            (
                                swa.colormap,
                                swa.border_pixel,
                                swa.bg_pixel,
                                swa.bit_gravity,
                            ) = (colormap, 0, 0, 1);
                            unsafe {
                                cw(
                                    dpy,
                                    root,
                                    pos.0,
                                    pos.1,
                                    w,
                                    h,
                                    0,
                                    24,
                                    1,
                                    visual,
                                    X11_CREATE_WINDOW_ATTR_MASK,
                                    &mut swa,
                                )
                            }
                        } else {
                            fallback_simple(&mut depth, &mut visual)
                        }
                    } else {
                        fallback_simple(&mut depth, &mut visual)
                    }
                }
                EmbeddedVisualPolicy::DefaultSimple => unsafe {
                    create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                },
            }
        } else {
            let create_explicit_visual = |target_depth: c_int,
                                          depth: &mut c_uint,
                                          visual: &mut Ptr,
                                          colormap: &mut c_ulong|
             -> Option<c_ulong> {
                let (cw, mv, cc) = (create_window?, match_visual?, create_cmap?);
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
                            create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                        })
                }
                StandaloneVisualPolicy::Explicit24BitTrueColor => {
                    create_explicit_visual(24, &mut depth, &mut visual, &mut colormap)
                        .unwrap_or_else(|| unsafe {
                            create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                        })
                }
                StandaloneVisualPolicy::InheritRoot => unsafe {
                    create_win(dpy, root, pos.0, pos.1, w, h, 0, 0, 0)
                },
            }
        };
        if win == 0 {
            if colormap != 0
                && let Some(fc) = free_cmap
            {
                unsafe { fc(dpy, colormap) };
            }
            unsafe {
                close_dpy(dpy);
                dlclose(lib)
            };
            return Err(WindowError::WindowCreateFailed);
        }
        if colormap == 0
            && let Some(ca) = change_attrs
        {
            let mut swa: XSetWindowAttributes = unsafe { std::mem::zeroed() };
            swa.bit_gravity = 1;
            unsafe { ca(dpy, win, 0x10, &mut swa) };
        }
        let xdnd_proxy_win = if parent != 0 {
            let pw = unsafe { create_win(dpy, root_win, -100, -100, 1, 1, 0, 0, 0) };
            if pw != 0
                && xdnd[0] != 0
                && let Some(cp) = change_prop
            {
                let ver: c_ulong = 5;
                let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
                unsafe {
                    cp(
                        dpy,
                        pw,
                        xdnd[0],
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
        if xdnd[0] != 0
            && let Some(cp) = change_prop
        {
            let ver: c_ulong = 5;
            unsafe {
                cp(
                    dpy,
                    win,
                    xdnd[0],
                    if atom_atom != 0 { atom_atom } else { 4 },
                    32,
                    0,
                    (&ver as *const c_ulong).cast(),
                    1,
                )
            };
        }
        if parent == 0
            && atom_wm_protocols != 0
            && let Some(cp) = change_prop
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
            && let Some(cp) = change_prop
        {
            // XEmbed v0 with XEMBED_MAPPED (1 << 0) so XEmbed-capable hosts deliver focus/activation.
            let info: [c_ulong; 2] = [0, 1];
            // SAFETY: `dpy` and `win` are valid X11 handles; `info` holds 2 format-32 `c_ulong` values.
            unsafe {
                cp(
                    dpy,
                    win,
                    atom_xembed_info,
                    atom_xembed_info,
                    32,
                    0,
                    info.as_ptr().cast(),
                    2,
                )
            };
        }
        if parent == 0 && dock_options.is_some() {
            let atom_ty = if atom_atom != 0 { atom_atom } else { 4 };
            if let Some(cp) = change_prop {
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
                            } else if let Some(dp) = delete_prop {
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
                        set_wm_normal_hints,
                        (pos.0, pos.1, w, h),
                    );
                }
            }
            if let Some(mrw) = move_resize_win {
                unsafe { mrw(dpy, win, pos.0, pos.1, w, h) };
            }
        }
        let gc = unsafe { create_gc(dpy, win, 0, null_mut()) };
        if gc.is_null() {
            unsafe { destroy_win(dpy, win) };
            if colormap != 0
                && let Some(fc) = free_cmap
            {
                unsafe { fc(dpy, colormap) };
            }
            unsafe {
                close_dpy(dpy);
                dlclose(lib)
            };
            return Err(WindowError::WindowCreateFailed);
        }
        unsafe {
            select_input(dpy, win, 0x0062_807F);
            if parent != 0 {
                select_input(dpy, parent, 0x0002_0000);
            }
            if parent == 0 && root_win != 0 && root_win != win {
                select_input(dpy, root_win, 0x0040_0000);
            }
            map_win(dpy, win);
            if let Some(xsync) = sync {
                xsync(dpy, 0);
            } else {
                flush(dpy);
            }
        }
        let xcb = XcbChecked::load(dpy);
        let shm_fns = XShmFns::load(dpy);
        let ime_state = Box::into_raw(Box::new(X11ImeState::new()));
        let (xim, xic) = Self::init_xim(lib, dpy, win, xfree, ime_state);
        let mut this = Self {
            lib,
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
            host_sized: false,
            cur_w: w,
            cur_h: h,
            wake: Arc::new(WakeFd::new()),
            bgra: Vec::new(),
            clipboard: None,
            atom_clipboard,
            atom_utf8,
            atom_text_plain_utf8,
            atom_incr,
            atom_targets,
            atom_atom,
            atom_prop,
            atom_rm,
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
            xdnd_cached_paths: Vec::new(),
            xdnd_peeked: false,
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
            shm_fns,
            shm_buf: None,
            shm_disabled: false,
            xim,
            xic,
            ime_state,
            pending,
            next_event,
            peek_event,
            create_image,
            put_image,
            flush,
            resize_win,
            move_resize_win,
            map_win,
            unmap_win,
            free_gc,
            destroy_win,
            close_dpy,
            connection_number,
            get_attrs,
            lookup_string,
            utf8_lookup_string,
            filter_event,
            set_ic_focus,
            unset_ic_focus,
            reset_ic,
            destroy_ic,
            close_im,
            set_ic_values,
            va_create_nested_list,
            set_wm_normal_hints,
            get_wm_normal_hints,
            set_input_focus,
            set_error_handler,
            sync,
            set_sel_owner,
            get_sel_owner,
            convert_sel,
            change_prop,
            delete_prop,
            get_win_prop,
            xfree,
            send_event,
            check_typed_win_event,
            keysym_to_keycode,
            rm_string,
            translate_coords,
            create_font_cursor,
            define_cursor,
            undefine_cursor,
            free_cursor,
            ungrab_pointer,
        };
        if this.parent != 0 {
            this.install_xdnd_proxy();
        }
        Ok(this)
    }

    fn intern(&self, name: &[u8]) -> c_ulong {
        let f = opt_sym!(
            self.lib,
            "XInternAtom",
            unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_ulong
        );
        f.map_or(0, |ia| unsafe { ia(self.dpy, name.as_ptr().cast(), 0) })
    }
    fn top_level_ancestor(&self) -> c_ulong {
        let mut cur = if self.parent != 0 {
            self.parent
        } else {
            self.win
        };
        let Some(qt) = opt_sym!(
            self.lib,
            "XQueryTree",
            unsafe extern "C" fn(
                Ptr,
                c_ulong,
                *mut c_ulong,
                *mut c_ulong,
                *mut *mut c_ulong,
                *mut c_uint,
            ) -> c_int
        ) else {
            return cur;
        };
        for _ in 0..32 {
            let (mut r, mut p, mut ch, mut n) = (0, 0, null_mut(), 0);
            if unsafe { qt(self.dpy, cur, &mut r, &mut p, &mut ch, &mut n) } == 0 {
                break;
            }
            if !ch.is_null()
                && let Some(xf) = self.xfree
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
                .get_sel_owner
                .is_some_and(|gso| unsafe { gso(self.dpy, cm_atom) } != 0);
        let has_argb = has_cm
            && opt_sym!(
                self.lib,
                "XMatchVisualInfo",
                unsafe extern "C" fn(Ptr, c_int, c_int, c_int, *mut XVisualInfo) -> c_int
            )
            .is_some_and(|mv| {
                let mut vi: XVisualInfo = unsafe { std::mem::zeroed() };
                unsafe { mv(self.dpy, self.screen, 32, 4, &mut vi) != 0 }
            });
        let mut has_blur = false;
        if has_argb && let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree) {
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
    pub(super) fn set_visible(&mut self, visible: bool) {
        if self.destroyed || self.disconnected {
            return;
        }
        if visible {
            unsafe {
                (self.map_win)(self.dpy, self.win);
                (self.flush)(self.dpy);
            }
        } else if let Some(um) = self.unmap_win {
            unsafe {
                um(self.dpy, self.win);
                (self.flush)(self.dpy);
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
            && let Some(cp) = self.change_prop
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
            && let Some(se) = self.send_event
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
                (self.flush)(self.dpy);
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
        let (lw, lh) =
            crate::clamp_size_to_bounds(req.size, req.min_size, None, Some((wa.2, wa.3)));
        let mut ex = 0;
        let mut ey = 0;
        let mut ch = 0 as c_ulong;
        if let Some(tc) = self.translate_coords {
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
        let (lx, ly) = crate::resolve_placement(req.placement, (lw, lh), ed_rect, wa);
        let (px, py) = (
            (f64::from(lx) * s).round() as i32,
            (f64::from(ly) * s).round() as i32,
        );
        let (pw, ph) = (
            (f64::from(lw) * s).round().max(1.0) as u32,
            (f64::from(lh) * s).round().max(1.0) as u32,
        );
        let mut child = Self::open_inner(
            0,
            (px, py),
            pw,
            ph,
            granted >= crate::Backdrop::Translucent,
            None,
            false,
        )?;
        child.set_scale(s);
        child.set_title(&req.title);
        let host_top = self.top_level_ancestor();
        if host_top != 0
            && let Some(stf) = opt_sym!(
                child.lib,
                "XSetTransientForHint",
                unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int
            )
        {
            unsafe { stf(child.dpy, child.win, host_top) };
        }
        if let Some(cp) = child.change_prop {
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
        if let Some(snh) = child.set_wm_normal_hints {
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
        unsafe { (child.flush)(child.dpy) };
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

    fn set_background_black(&self) {
        let set_bg = opt_sym!(
            self.lib,
            "XSetWindowBackground",
            unsafe extern "C" fn(Ptr, c_ulong, c_ulong) -> c_int
        );
        if let Some(f) = set_bg {
            // Opaque black on 32-bit ARGB (0xFF00_0000); on 24-bit TrueColor the high byte is ignored.
            unsafe {
                f(self.dpy, self.win, 0xFF00_0000 as c_ulong);
                (self.flush)(self.dpy);
            }
        }
    }

    fn disable_maximize(&self) {
        let Some(cp) = self.change_prop else {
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
            (self.flush)(self.dpy);
        }
    }

    fn apply_standalone_size_hints(&self) {
        let Some(snh) = self.set_wm_normal_hints else {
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
            if let Some(xsync) = self.sync {
                xsync(self.dpy, 0);
            } else {
                (self.flush)(self.dpy);
            }
        }
    }

    pub(super) fn center_child(&self) {
        let query_tree = opt_sym!(
            self.lib,
            "XQueryTree",
            unsafe extern "C" fn(
                Ptr,
                c_ulong,
                *mut c_ulong,
                *mut c_ulong,
                *mut *mut c_ulong,
                *mut c_uint,
            ) -> c_int
        );
        let move_win = opt_sym!(
            self.lib,
            "XMoveWindow",
            unsafe extern "C" fn(Ptr, c_ulong, c_int, c_int) -> c_int
        );
        let (Some(qt), Some(mw), Some(ga), Some(xf)) =
            (query_tree, move_win, self.get_attrs, self.xfree)
        else {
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
                (self.flush)(self.dpy);
            }
        }
    }

    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        if self.destroyed || self.disconnected {
            return;
        }
        let Some(snh) = self.set_wm_normal_hints else {
            return;
        };
        let mut hints: XSizeHints = unsafe { std::mem::zeroed() };
        let mut supplied: c_long = 0;
        if let Some(gnh) = self.get_wm_normal_hints {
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
            if let Some(xsync) = self.sync {
                xsync(self.dpy, 0);
            } else {
                (self.flush)(self.dpy);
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
        let fd = unsafe { (self.connection_number)(self.dpy) };
        (fd >= 0).then_some(fd)
    }
    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        (0, self.last_input_time)
    }
    pub(super) fn set_title(&mut self, title: &str) {
        if self.destroyed || self.disconnected {
            return;
        }
        if let Some(cp) = self.change_prop {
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
                (self.flush)(self.dpy);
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
            && let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree)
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
            && let Some(ga) = self.get_attrs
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
    fn delete_clip_prop(&self) {
        if let Some(dp) = self.delete_prop {
            unsafe {
                dp(self.dpy, self.win, self.atom_prop);
                (self.flush)(self.dpy);
            }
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
        let (Some(set_ic), Some(va), Some(xf)) =
            (self.set_ic_values, self.va_create_nested_list, self.xfree)
        else {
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
            (self.flush)(self.dpy);
        }
    }

    fn read_root_scale(&self) -> Option<f64> {
        if let (Some(gwp), Some(xf)) = (self.get_win_prop, self.xfree)
            && self.atom_rm != 0
            && self.root_win != 0
        {
            let (mut actual_type, mut actual_fmt, mut nitems, mut bytes_after) = (0, 0, 0, 0);
            let mut prop: *mut u8 = null_mut();
            if unsafe {
                gwp(
                    self.dpy,
                    self.root_win,
                    self.atom_rm,
                    0,
                    65536,
                    0,
                    31,
                    &mut actual_type,
                    &mut actual_fmt,
                    &mut nitems,
                    &mut bytes_after,
                    &mut prop,
                )
            } == 0
                && !prop.is_null()
            {
                let s = if actual_fmt == 8 && nitems > 0 {
                    std::ffi::CString::new(unsafe {
                        std::slice::from_raw_parts(prop, nitems as usize)
                    })
                    .ok()
                    .map(|cs| parse_xft_dpi(cs.as_ptr()))
                } else {
                    None
                };
                unsafe { xf(prop.cast()) };
                if s.is_some() {
                    return s;
                }
            }
        }
        self.rm_string
            .map(|f| parse_xft_dpi(unsafe { f(self.dpy) }))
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
        unsafe { (self.flush)(self.dpy) };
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

    pub(super) fn clipboard_get(&self) -> Option<String> {
        if self.destroyed || self.disconnected || self.atom_clipboard == 0 {
            return self.clipboard.clone();
        }
        if let Some(gso) = self.get_sel_owner {
            let owner = unsafe { gso(self.dpy, self.atom_clipboard) };
            if owner == self.win {
                return self.clipboard.clone();
            }
            if owner == 0 {
                return None;
            }
        }
        let (Some(cs), Some(ctwe), Some(gwp), Some(xf)) = (
            self.convert_sel,
            self.check_typed_win_event,
            self.get_win_prop,
            self.xfree,
        ) else {
            return self.clipboard.clone();
        };
        if self.atom_prop == 0 {
            return self.clipboard.clone();
        }
        let mut targets = [0 as c_ulong; 2];
        let mut target_count = 0usize;
        if self.atom_utf8 != 0 {
            targets[target_count] = self.atom_utf8;
            target_count += 1;
        }
        targets[target_count] = XA_STRING;
        target_count += 1;
        let mut ev = XEventBuf([0; 48]);
        let fd = unsafe { (self.connection_number)(self.dpy) };
        let atoms = self.clipboard_atoms();
        for &target in &targets[..target_count] {
            unsafe {
                cs(
                    self.dpy,
                    self.atom_clipboard,
                    target,
                    self.atom_prop,
                    self.win,
                    0,
                );
                (self.flush)(self.dpy);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
            let rejected = loop {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                if unsafe { ctwe(self.dpy, self.win, 31, (&mut ev as *mut XEventBuf).cast()) } != 0
                {
                    let sel = unsafe { &*(&ev as *const XEventBuf).cast::<XSelectionEvent>() };
                    if sel.selection != self.atom_clipboard {
                        continue;
                    }
                    if sel.property == 0 {
                        break true;
                    }
                    let (mut actual_type, mut actual_fmt, mut nitems, mut bytes_after) =
                        (0, 0, 0, 0);
                    let mut prop: *mut u8 = null_mut();
                    let rc = unsafe {
                        gwp(
                            self.dpy,
                            self.win,
                            self.atom_prop,
                            0,
                            262_144,
                            1,
                            0,
                            &mut actual_type,
                            &mut actual_fmt,
                            &mut nitems,
                            &mut bytes_after,
                            &mut prop,
                        )
                    };
                    if rc != 0 || prop.is_null() {
                        if !prop.is_null() {
                            unsafe { xf(prop.cast()) };
                        }
                        return None;
                    }
                    let is_incr = atoms.incr != 0 && actual_type == atoms.incr;
                    if !is_incr {
                        if bytes_after > 0 {
                            unsafe { xf(prop.cast()) };
                            self.delete_clip_prop();
                            return None;
                        }
                        let bytes = unsafe { std::slice::from_raw_parts(prop, nitems as usize) };
                        let out = decode_x11_clipboard_bytes(actual_type, actual_fmt, bytes, atoms);
                        unsafe { xf(prop.cast()) };
                        return out;
                    }
                    unsafe {
                        xf(prop.cast());
                        (self.flush)(self.dpy);
                    }
                    let mut incr = IncrAssembler::new(atoms);
                    let incr_deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(500);
                    loop {
                        if std::time::Instant::now() >= incr_deadline {
                            return None;
                        }
                        if unsafe {
                            ctwe(self.dpy, self.win, 28, (&mut ev as *mut XEventBuf).cast())
                        } != 0
                        {
                            let pev =
                                unsafe { &*(&ev as *const XEventBuf).cast::<XPropertyEvent>() };
                            if pev.atom == self.atom_prop && pev.state == 0 {
                                let (mut c_ty, mut c_fmt, mut c_n, mut c_after) = (0, 0, 0, 0);
                                let mut c_prop: *mut u8 = null_mut();
                                let crc = unsafe {
                                    gwp(
                                        self.dpy,
                                        self.win,
                                        self.atom_prop,
                                        0,
                                        262_144,
                                        1,
                                        0,
                                        &mut c_ty,
                                        &mut c_fmt,
                                        &mut c_n,
                                        &mut c_after,
                                        &mut c_prop,
                                    )
                                };
                                if crc != 0 || c_prop.is_null() {
                                    if !c_prop.is_null() {
                                        unsafe { xf(c_prop.cast()) };
                                    }
                                    return None;
                                }
                                if c_after > 0 {
                                    unsafe { xf(c_prop.cast()) };
                                    self.delete_clip_prop();
                                    return None;
                                }
                                let chunk =
                                    unsafe { std::slice::from_raw_parts(c_prop, c_n as usize) };
                                let step = incr.push_chunk(c_ty, c_fmt, chunk);
                                unsafe {
                                    xf(c_prop.cast());
                                    (self.flush)(self.dpy);
                                }
                                match step {
                                    Ok(true) => continue,
                                    Ok(false) => return incr.finish(),
                                    Err(()) => return None,
                                }
                            }
                            continue;
                        }
                        let rem =
                            incr_deadline.saturating_duration_since(std::time::Instant::now());
                        if rem.is_zero() || fd < 0 {
                            return None;
                        }
                        let mut pfd = PollFd {
                            fd,
                            events: POLLIN,
                            revents: 0,
                        };
                        let _ = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
                    }
                }
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() || fd < 0 {
                    return None;
                }
                let mut pfd = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                let _ = unsafe { poll(&mut pfd, 1, rem.as_millis().min(20) as c_int) };
            };
            if !rejected {
                return None;
            }
        }
        None
    }

    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        self.clipboard = Some(text.to_owned());
        if self.destroyed || self.disconnected {
            return false;
        }
        if self.atom_clipboard != 0
            && let Some(sso) = self.set_sel_owner
        {
            unsafe {
                sso(self.dpy, self.atom_clipboard, self.win, 0);
                (self.flush)(self.dpy);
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
        let (Some(xcb), Some(k2c)) = (self.xcb.as_ref(), self.keysym_to_keycode) else {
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
        unsafe { (self.flush)(self.dpy) };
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
        let key = unsafe { std::ptr::read((ev as *const XEventBuf).cast::<XKeyEvent>()) };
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
        unsafe { (self.flush)(self.dpy) };
        let _ = xcb.send_event_checked(true, self.parent as u32, mask, &wire);
    }
    fn set_input_focus_window(&self, target: c_ulong, timestamp: u32) {
        const REVERT_TO_PARENT: u8 = 2;
        if let Some(xcb) = self.xcb.as_ref() {
            // SAFETY: `self.dpy` is a live X11 display handle; flush pending Xlib requests before XCB.
            unsafe { (self.flush)(self.dpy) };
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
        let (Some(f), Some(seh), Some(xsync)) =
            (self.set_input_focus, self.set_error_handler, self.sync)
        else {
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
            unsafe { (self.flush)(self.dpy) };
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
            unsafe { (self.flush)(self.dpy) };
            let _ = xcb.send_event_checked(false, self.parent as u32, 0, &wire);
        } else if let Some(se) = self.send_event {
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
                (self.flush)(self.dpy);
            }
        }
    }

    fn has_active_preedit(&self) -> bool {
        // SAFETY: `self.ime_state` is owned by `self` and accessed on the UI thread.
        !self.ime_state.is_null() && unsafe { !(&*self.ime_state).preedit.is_empty() }
    }

    fn reset_xic_preedit(&mut self) {
        if !self.xic.is_null()
            && let Some(reset_fn) = self.reset_ic
        {
            // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`; any non-null buffer
            // returned by `Xutf8ResetIC` / `XmbResetIC` is Xlib-allocated and freed via `XFree`.
            let buf = unsafe { reset_fn(self.xic) };
            if !buf.is_null()
                && let Some(xf) = self.xfree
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
            && let Some(f) = self.set_ic_focus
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
            && let Some(f) = self.unset_ic_focus
        {
            // SAFETY: `self.xic` is a live XIC belonging to `self.dpy`.
            unsafe { f(self.xic) };
        }
        self.queued.push(NativeEvent::FocusChanged(false));
    }

    fn reset_input(&mut self, reason: ResetReason) {
        if reason.resets_keyboard() {
            self.pending_repeat_key = None;
            self.keys.clear_held();
            self.mod_tracker.clear();
            if !self.ime_state.is_null() {
                // SAFETY: `self.ime_state` is owned by `self` and accessed on the UI thread.
                unsafe { &mut *self.ime_state }.clear();
                self.flush_ime_state_into_queued();
            }
        }
        let _ = apply_pointer_reset(reason, &mut self.buttons_down, false, &mut self.queued);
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
        if let Some(ungrab) = self.ungrab_pointer {
            unsafe { ungrab(self.dpy, c_ulong::from(press.time)) };
        }
        if let Some(sync) = self.sync {
            unsafe { sync(self.dpy, 0) };
        } else {
            unsafe { (self.flush)(self.dpy) };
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
            (self.flush)(self.dpy);
            (self.pending)(self.dpy) > 0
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
        let primary_fd = (!self.destroyed && !self.disconnected)
            .then(|| self.event_fd())
            .flatten();
        let (wake, primary_disc) = if self.outbound_drag.is_some()
            && let Some(conn) = &self.x11rb_conn
        {
            let cap_ms = Some(timeout_ms.map_or(16, |ms| ms.min(16)));
            let mut combined = Vec::with_capacity(extra_fds.len() + 1);
            combined.extend_from_slice(extra_fds);
            combined.push(conn.stream().as_raw_fd());
            poll_many_fds_detailed_with_disc(primary_fd, &combined, &self.wake, cap_ms)
        } else {
            poll_many_fds_detailed_with_disc(primary_fd, extra_fds, &self.wake, timeout_ms)
        };
        if primary_disc {
            self.disconnected = true;
            self.close_pending = true;
            return super::WaitWake::Primary;
        }
        wake
    }

    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        if self.has_pending_events() {
            return true;
        }
        if self.destroyed || self.disconnected {
            return false;
        }
        let dpy_fd = unsafe { (self.connection_number)(self.dpy) };
        if self.outbound_drag.is_some()
            && let Some(conn) = &self.x11rb_conn
        {
            let x11rb_fd = conn.stream().as_raw_fd();
            let cap_ms = timeout_ms.map_or(16, |ms| ms.min(16)) as c_int;
            let wfd = self.wake.raw();
            let mut pfds = [
                PollFd {
                    fd: dpy_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: x11rb_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: wfd,
                    events: POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if wfd >= 0 { 3 } else { 2 };
            let rc = unsafe { poll(pfds.as_mut_ptr(), nfds, cap_ms) };
            if rc > 0 {
                if dpy_fd >= 0 && (pfds[0].revents & (POLLHUP | POLLERR)) != 0 {
                    self.disconnected = true;
                    self.close_pending = true;
                    return true;
                }
                if wfd >= 0 && (pfds[2].revents & POLLIN) != 0 {
                    self.wake.drain();
                }
                return true;
            }
            return rc == 0 && timeout_ms != Some(0);
        }
        let (dpy_ready, wake_ready, dpy_disc) = poll_two_fds(dpy_fd, &self.wake, timeout_ms);
        if dpy_disc {
            self.disconnected = true;
            self.close_pending = true;
            return true;
        }
        dpy_ready || wake_ready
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
        unsafe { (self.flush)(self.dpy) };
        let _ = xcb.send_event_checked(false, target as u32, 0, &wire);
    }
    fn uninstall_xdnd_proxy(&mut self) {
        if self.xdnd_proxy_owner != 0 {
            let top = self.xdnd_proxy_owner as u32;
            let proxy = self.xdnd_proxy_atom as u32;
            let aware = self.xdnd[0] as u32;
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
                    unsafe { (self.flush)(self.dpy) };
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
        let aware = self.xdnd[0];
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
        unsafe { (self.flush)(self.dpy) };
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
            self.xdnd[9],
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
        unsafe { (self.flush)(self.dpy) };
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

    fn fetch_xdnd_uris(
        &mut self,
        offer_atom: c_ulong,
        time: c_ulong,
        is_peek: bool,
    ) -> Vec<String> {
        let (Some(cs), Some(ctwe), Some(gwp), Some(xf)) = (
            self.convert_sel,
            self.check_typed_win_event,
            self.get_win_prop,
            self.xfree,
        ) else {
            return Vec::new();
        };
        let (sel, prop_atom) = (self.xdnd[7], self.atom_prop);
        if sel == 0 || offer_atom == 0 || prop_atom == 0 {
            return Vec::new();
        }
        // During hover peek (`is_peek`), do a single fast non-blocking attempt (80 ms cap) so we
        // capture eager Wayland drag offers *before* compositors like Hyprland's XWM overwrite
        // `m_dndDataOffers[0]` with the Wayland clipboard on `dropDrag -> onKeyboardFocus`.
        // On drop (`!is_peek`), retry briefly if the source rejects with `property == 0` while
        // focus/selection settles.
        let delays: &[u64] = if is_peek { &[0] } else { &[0, 15, 30, 50] };
        let timeout_ms = if is_peek { 80 } else { 400 };
        let fd = unsafe { (self.connection_number)(self.dpy) };
        let mut ev = XEventBuf([0; 48]);
        for (attempt, &delay_ms) in delays.iter().enumerate() {
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            // Drain any stale queued `SelectionNotify` before issuing a fresh request so a late
            // reply from a timed-out hover peek cannot masquerade as the answer to this request.
            while unsafe { ctwe(self.dpy, self.win, 31, (&mut ev as *mut XEventBuf).cast()) } != 0 {
            }
            let req_time = if attempt == 0 { time } else { 0 };
            unsafe {
                cs(self.dpy, sel, offer_atom, prop_atom, self.win, req_time);
                (self.flush)(self.dpy);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
            let mut rejected = false;
            while std::time::Instant::now() < deadline {
                if unsafe { ctwe(self.dpy, self.win, 31, (&mut ev as *mut XEventBuf).cast()) } != 0
                {
                    let s = unsafe { &*(&ev as *const XEventBuf).cast::<XSelectionEvent>() };
                    if s.selection != sel {
                        continue;
                    }
                    if s.property == 0 {
                        rejected = true;
                        break;
                    }
                    let (mut ty, mut fmt, mut n, mut after, mut ptr) = (0, 0, 0, 0, null_mut());
                    let ok = unsafe {
                        gwp(
                            self.dpy, self.win, s.property, 0, 65536, 1, 0, &mut ty, &mut fmt,
                            &mut n, &mut after, &mut ptr,
                        )
                    } == 0
                        && !ptr.is_null();
                    let paths = if ok && fmt == 8 && n > 0 {
                        let raw = unsafe { std::slice::from_raw_parts(ptr, n as usize) };
                        let mut parsed = crate::dnd::parse_uri_list(raw);
                        if parsed.is_empty()
                            && let Ok(text) = std::str::from_utf8(raw)
                        {
                            for line in text.lines().map(str::trim) {
                                if line.starts_with('/') && !line.contains('\0') {
                                    parsed.push(line.to_owned());
                                }
                            }
                        }
                        parsed
                    } else {
                        Vec::new()
                    };
                    if !ptr.is_null() {
                        unsafe { xf(ptr.cast()) };
                    }
                    return paths;
                }
                if fd >= 0 {
                    let mut pfd = PollFd {
                        fd,
                        events: POLLIN,
                        revents: 0,
                    };
                    let _ = unsafe { poll(&mut pfd, 1, 10) };
                }
            }
            if !rejected {
                break;
            }
        }
        Vec::new()
    }
    fn handle_xdnd(&mut self, cm: &XClientMessageEvent) -> bool {
        let [_, enter, pos, leave, drop_ev, status, finished, _, copy, _] = self.xdnd;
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
            self.xdnd_offer_atom =
                self.xdnd_pick_file_offer_from_src(src, Some(&cm.data[2..]), cm.data[1] & 1 != 0);
            // Direct drops targeting `self.win` are already inside our bounds: peek the URI list
            // once while the compositor's drag offer is still active (Hyprland's XWM overwrites
            // `m_dndDataOffers[0]` with the Wayland clipboard when `dropDrag` triggers
            // `onKeyboardFocus -> sendSelectionToDevice`). Proxied drops on `top` defer peeking
            // and `Enter` until `XdndPosition` confirms the pointer is inside `self.win`.
            if !via_proxy && self.xdnd_offer_atom != 0 {
                self.xdnd_peeked = true;
                self.xdnd_cached_paths = self.fetch_xdnd_uris(self.xdnd_offer_atom, 0, true);
                self.xdnd_entered = true;
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Enter(
                        crate::dnd::DropData::Files(self.xdnd_cached_paths.clone()),
                    )));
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
                self.xdnd_offer_atom = self.xdnd_pick_file_offer_from_src(src, None, true);
            }
            let (rx, ry) = (
                c_int::from((cm.data[2] >> 16) as i16),
                c_int::from(cm.data[2] as i16),
            );
            let (mut wx, mut wy, mut child) = (rx, ry, 0 as c_ulong);
            if let Some(tc) = self.translate_coords {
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
            if accepted && !self.xdnd_peeked && self.xdnd_cached_paths.is_empty() {
                self.xdnd_peeked = true;
                self.xdnd_cached_paths =
                    self.fetch_xdnd_uris(self.xdnd_offer_atom, cm.data[3] as c_ulong, true);
            }
            if accepted && !self.xdnd_entered {
                self.xdnd_entered = true;
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Enter(
                        crate::dnd::DropData::Files(self.xdnd_cached_paths.clone()),
                    )));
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
            if accepted {
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Hover {
                        x: wx as f32,
                        y: wy as f32,
                    }));
            }
            return true;
        }
        if cm.message_type == leave && leave != 0 {
            (self.xdnd_src, self.xdnd_offer_atom) = (0, 0);
            self.xdnd_cached_paths.clear();
            self.xdnd_peeked = false;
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
            let paths = if !cached.is_empty() {
                cached
            } else if offer != 0 {
                self.fetch_xdnd_uris(offer, cm.data[2] as c_ulong, false)
            } else {
                Vec::new()
            };
            self.send_xdnd_msg(
                src,
                finished,
                [
                    reply_win as c_long,
                    c_long::from(!paths.is_empty()),
                    if paths.is_empty() { 0 } else { copy as c_long },
                    0,
                    0,
                ],
            );
            (self.xdnd_src, self.xdnd_offer_atom, self.xdnd_entered) = (0, 0, false);
            if !paths.is_empty() {
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Drop(
                        crate::dnd::DropData::Files(paths),
                    )));
            } else {
                self.queued
                    .push(NativeEvent::FileDrop(crate::dnd::InboundDropEvent::Leave));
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
            && let Some(utf8_fn) = self.utf8_lookup_string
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
        let n = self.lookup_string.map_or(0, |f| unsafe {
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
        let any = unsafe { &*(next as *const XEventBuf).cast::<XAnyEvent>() };
        if any.ev_type != 2 || any.window != win {
            return false;
        }
        // SAFETY: `ev_type == 2` is `KeyPress`, whose layout is `XKeyEvent`.
        let press = unsafe { &*(next as *const XEventBuf).cast::<XKeyEvent>() };
        press.keycode == release.keycode && press.time == release.time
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
        let mut pending_resize: Option<(u32, u32, bool)> = None;
        while unsafe { (self.pending)(self.dpy) } > 0 {
            unsafe { (self.next_event)(self.dpy, (&mut ev as *mut XEventBuf).cast()) };
            let any = unsafe { &*(&ev as *const XEventBuf).cast::<XAnyEvent>() };
            let (ev_win, ev_type) = (any.window, any.ev_type);
            if matches!(ev_type, 2 | 3) && ev_win == self.win {
                let key_ev = unsafe { &*(&ev as *const XEventBuf).cast::<XKeyEvent>() };
                self.last_input_time = key_ev.time as u32;
                let is_press = ev_type == 2;
                if !is_press {
                    if let Some(peek) = self.peek_event
                        && unsafe { (self.pending)(self.dpy) } > 0
                    {
                        let mut next = XEventBuf([0; 48]);
                        // SAFETY: `self.dpy` is live and `next` has `XEvent` alignment and size.
                        unsafe { peek(self.dpy, (&mut next as *mut XEventBuf).cast()) };
                        if Self::is_auto_repeat_pair(key_ev, &next, self.win) {
                            self.pending_repeat_key = Some((key_ev.keycode, key_ev.time));
                            continue;
                        }
                    }
                    self.pending_repeat_key = None;
                }
                let is_repeat = is_press
                    && self.pending_repeat_key.take() == Some((key_ev.keycode, key_ev.time));
                if !self.xic.is_null()
                    && (self.keys.accepts_text() || self.has_active_preedit())
                    && let Some(fe) = self.filter_event
                    && unsafe { fe((&mut ev as *mut XEventBuf).cast(), 0) } != 0
                {
                    self.flush_ime_state_into_queued();
                    if is_press {
                        let _ = self.keys.admit_composing(key_ev.keycode, is_repeat);
                    }
                    continue;
                }
                self.flush_ime_state_into_queued();
                let pre_mods = x11_mods(key_ev.state as i32);
                let (ks, text, is_ime_commit) = self.lookup_key_event(&mut ev, is_press);
                if is_ime_commit && !self.ime_state.is_null() {
                    let _ = self.keys.admit_composing(key_ev.keycode, is_repeat);
                    unsafe {
                        let st = &mut *self.ime_state;
                        st.clear();
                        st.events.push(NativeImeEvent::Commit(text));
                    }
                    self.flush_ime_state_into_queued();
                    continue;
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
                        self.forward_raw_key(&ev);
                    }
                    if !is_repeat {
                        self.queued.push(NativeEvent::ModifiersChanged(mods));
                    }
                } else if !kept {
                    self.forward_raw_key(&ev);
                    self.queued.push(NativeEvent::KeyPassed {
                        key,
                        mods,
                        pressed: is_press,
                        xkb: None,
                    });
                } else if is_press {
                    self.queued.push(NativeEvent::KeyDown {
                        key,
                        code,
                        text,
                        mods,
                        repeat: is_repeat,
                    });
                } else {
                    self.queued.push(NativeEvent::KeyUp { key, code, mods });
                }
                continue;
            }
            if !self.xic.is_null()
                && let Some(fe) = self.filter_event
                && unsafe { fe((&mut ev as *mut XEventBuf).cast(), 0) } != 0
            {
                self.flush_ime_state_into_queued();
                continue;
            }
            self.flush_ime_state_into_queued();
            if ev_type == 22 && self.parent != 0 && ev_win == self.parent {
                let cfg = unsafe { &*(&ev as *const XEventBuf).cast::<XConfigureEvent>() };
                pending_resize = Some((cfg.width.max(1) as u32, cfg.height.max(1) as u32, true));
                continue;
            }
            if ev_type == 28 && ev_win == self.root_win && self.atom_rm != 0 {
                let prop_ev = unsafe { &*(&ev as *const XEventBuf).cast::<XPropertyEvent>() };
                if prop_ev.atom == self.atom_rm
                    && self.parent == 0
                    && let Some(new_scale) = self.read_root_scale()
                    && let Some(changed) = self.scale_state.on_os_scale(new_scale, 1e-4)
                {
                    self.queued.push(NativeEvent::ScaleChanged(changed));
                    if self.standalone {
                        self.apply_standalone_size_hints();
                    }
                }
                continue;
            }
            if ev_type == 33 && self.xdnd_proxy_win != 0 && ev_win == self.xdnd_proxy_win {
                let cm = unsafe { &*(&ev as *const XEventBuf).cast::<XClientMessageEvent>() };
                let _ = self.handle_xdnd(cm);
                continue;
            }
            if ev_type == 17 {
                // SAFETY: `ev_type == 17` is `DestroyNotify`, whose layout is `XDestroyWindowEvent`.
                let dev = unsafe { &*(&ev as *const XEventBuf).cast::<XDestroyWindowEvent>() };
                if dev.window == self.win {
                    self.destroyed = true;
                    // Clear local input/IME state only — avoid blocking Xlib `Xutf8ResetIC`
                    // after the X window is already destroyed.
                    self.reset_input(ResetReason::Destroyed);
                    return;
                }
                continue;
            }
            if ev_type == 18 {
                // SAFETY: `ev_type == 18` is `UnmapNotify`, whose layout is `XUnmapEvent`.
                let uev = unsafe { &*(&ev as *const XEventBuf).cast::<XUnmapEvent>() };
                if uev.window == self.win {
                    self.reset_input(ResetReason::Unmapped);
                    self.reset_xic_preedit();
                }
                continue;
            }
            if ev_type == 21 {
                // SAFETY: `ev_type == 21` is `ReparentNotify`, whose layout is `XReparentEvent`.
                let rev = unsafe { &*(&ev as *const XEventBuf).cast::<XReparentEvent>() };
                if rev.window == self.win
                    && self.parent != 0
                    && rev.parent != 0
                    && rev.parent != self.root_win
                    && rev.parent != self.parent
                {
                    self.parent = rev.parent;
                    self.select_input_checked(self.parent, 0x0002_0000);
                }
                if self.parent != 0 && (ev_win == self.win || ev_win == self.parent) {
                    self.install_xdnd_proxy();
                }
                continue;
            }
            if ev_type == 19 && self.parent != 0 && (ev_win == self.win || ev_win == self.parent) {
                self.install_xdnd_proxy();
                if ev_win != self.win {
                    continue;
                }
            }
            if ev_win != self.win {
                continue;
            }
            match ev_type {
                4 => {
                    let btn_ev = unsafe {
                        &*(&ev as *const XEventBuf).cast::<super::dnd_outbound::XButtonEvent>()
                    };
                    self.last_input_time = btn_ev.time as u32;
                    if let Some(press) = super::dnd_outbound::x11_pointer_event_from_button(btn_ev)
                    {
                        self.last_press = Some(press);
                    }
                    if btn_ev.button == 1
                        && let (Some(session), Some(conn)) =
                            (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref())
                    {
                        let syn = super::dnd_outbound::x11_synthetic_button_press(btn_ev);
                        if !matches!(
                            session.handle_event(conn, &syn),
                            Ok(matari_audio_drag_and_drop::X11SessionStatus::Active)
                        ) {
                            self.outbound_drag = None;
                            self.outbound_drag_lmb_released = false;
                            self.wake.wake();
                        }
                    }
                    let mods = x11_mods(btn_ev.state as i32);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (btn_ev.x as f32, btn_ev.y as f32);
                    self.last_pos = (x, y);
                    match btn_ev.button {
                        4 => self.queued.push(NativeEvent::Wheel(0.0, 1.0, mods)),
                        5 => self.queued.push(NativeEvent::Wheel(0.0, -1.0, mods)),
                        6 => self.queued.push(NativeEvent::Wheel(-1.0, 0.0, mods)),
                        7 => self.queued.push(NativeEvent::Wheel(1.0, 0.0, mods)),
                        btn => {
                            if let Some(mapped) = x11_button(btn) {
                                self.buttons_down.insert(mapped);
                                self.queued
                                    .push(NativeEvent::PointerDown(mapped, x, y, mods));
                            }
                        }
                    }
                }
                5 => {
                    let btn_ev = unsafe {
                        &*(&ev as *const XEventBuf).cast::<super::dnd_outbound::XButtonEvent>()
                    };
                    self.last_input_time = btn_ev.time as u32;
                    if btn_ev.button == 1
                        && let (Some(session), Some(conn)) =
                            (self.outbound_drag.as_mut(), self.x11rb_conn.as_deref())
                    {
                        self.outbound_drag_lmb_released = true;
                        let syn = super::dnd_outbound::x11_synthetic_button_release(btn_ev);
                        if !matches!(
                            session.handle_event(conn, &syn),
                            Ok(matari_audio_drag_and_drop::X11SessionStatus::Active)
                        ) {
                            self.outbound_drag = None;
                            self.outbound_drag_lmb_released = false;
                            self.wake.wake();
                        }
                    }
                    let mods = x11_mods(btn_ev.state as i32);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (btn_ev.x as f32, btn_ev.y as f32);
                    self.last_pos = (x, y);
                    match btn_ev.button {
                        4..=7 => {}
                        btn => {
                            if let Some(mapped) = x11_button(btn) {
                                self.buttons_down.remove(mapped);
                                self.queued.push(NativeEvent::PointerUp(mapped, x, y, mods));
                            }
                        }
                    }
                }
                6 => {
                    let mot = unsafe { &*(&ev as *const XEventBuf).cast::<XMotionEvent>() };
                    let mods = x11_mods(mot.state as i32);
                    self.mod_tracker.reconcile(mods);
                    let (x, y) = (mot.x as f32, mot.y as f32);
                    self.last_pos = (x, y);
                    self.queued.push(NativeEvent::PointerMove(x, y, mods));
                }
                7 => self.queued.push(NativeEvent::PointerEnter),
                8 => self.queued.push(NativeEvent::PointerLeave),
                9 => {
                    let xf = unsafe { &*(&ev as *const XEventBuf).cast::<XFocusChangeEvent>() };
                    if !x11_is_real_focus_event(xf.detail) {
                        continue;
                    }
                    self.focus_gained();
                }
                10 => {
                    let xf = unsafe { &*(&ev as *const XEventBuf).cast::<XFocusChangeEvent>() };
                    if !x11_is_real_focus_event(xf.detail) {
                        continue;
                    }
                    self.focus_lost();
                }
                12 => self.queued.push(NativeEvent::Expose),
                22 => {
                    if !pending_resize.is_some_and(|(_, _, fp)| fp) {
                        let cfg = unsafe { &*(&ev as *const XEventBuf).cast::<XConfigureEvent>() };
                        pending_resize =
                            Some((cfg.width.max(1) as u32, cfg.height.max(1) as u32, false));
                    }
                }
                30 => self.serve_selection_request(unsafe {
                    &*(&ev as *const XEventBuf).cast::<XSelectionRequestEvent>()
                }),
                33 => {
                    let cm = unsafe { &*(&ev as *const XEventBuf).cast::<XClientMessageEvent>() };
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
                                    && let Some(f) = self.set_ic_focus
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
        if let Some((w, h, from_parent)) = pending_resize
            && !self.host_sized
            && (w, h) != (self.cur_w, self.cur_h)
        {
            (self.cur_w, self.cur_h) = (w, h);
            if from_parent {
                unsafe {
                    (self.resize_win)(self.dpy, self.win, w, h);
                    (self.flush)(self.dpy);
                }
            }
            self.queued.push(NativeEvent::Resize(w, h));
        }
        self.pump_outbound_drag();
    }

    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        self.pump_x11_events();
        self.queued.drain_into(out);
    }

    fn ensure_shm_buffer(&mut self, w: u32, h: u32) -> bool {
        if self.shm_disabled {
            return false;
        }
        let (Some(fns), Some(xcb)) = (self.shm_fns.as_ref(), self.xcb.as_ref()) else {
            return false;
        };
        if self
            .shm_buf
            .as_ref()
            .is_some_and(|b| b.width == w && b.height == h && b.attached)
        {
            return true;
        }
        if let Some(old) = self.shm_buf.take() {
            old.destroy(self.dpy, self.flush, Some(xcb));
        }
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
            unsafe { (self.flush)(self.dpy) };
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
        self.shm_buf = Some(XShmBuffer {
            image: img,
            info,
            width: w,
            height: h,
            size,
            attached: true,
        });
        true
    }

    #[cfg(test)]
    pub(super) fn uses_mit_shm(&self) -> bool {
        self.shm_buf.as_ref().is_some_and(|b| b.attached)
    }

    pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
        if self.destroyed || self.disconnected {
            return Err(WindowError::PresentFailed);
        }
        if self.ensure_shm_buffer(w, h)
            && let (Some(fns), Some(shm)) = (self.shm_fns.as_ref(), self.shm_buf.as_mut())
            && shm.size >= rgba.len()
        {
            let dst = unsafe {
                std::slice::from_raw_parts_mut(shm.info.shmaddr.cast::<u8>(), rgba.len())
            };
            for (s, d) in rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            }
            unsafe {
                (fns.put_image)(self.dpy, self.win, self.gc, shm.image, 0, 0, 0, 0, w, h, 0);
                if let Some(xsync) = self.sync {
                    xsync(self.dpy, 0);
                } else {
                    (self.flush)(self.dpy);
                }
            }
            return Ok(());
        }
        rgba_to_bgra(rgba, &mut self.bgra);
        let img = unsafe {
            (self.create_image)(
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
        unsafe {
            (self.put_image)(self.dpy, self.win, self.gc, img, 0, 0, 0, 0, w, h);
            (self.flush)(self.dpy);
            (*img).data = null_mut();
            if let Some(d) = (*img).f.destroy_image {
                d(img);
            }
        }
        Ok(())
    }

    pub(super) const fn set_host_sized(&mut self) {
        self.host_sized = self.parent != 0;
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        (self.cur_w, self.cur_h) = (w, h);
        if self.destroyed || self.disconnected {
            return;
        }
        unsafe {
            (self.resize_win)(self.dpy, self.win, w, h);
            (self.flush)(self.dpy);
        }
    }
    fn refresh_dock_geometry(&mut self, output: Option<&str>) -> Vec<(i32, i32, u32, u32)> {
        if self.root_win != 0
            && let Some(ga) = self.get_attrs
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
                    self.set_wm_normal_hints,
                    (px, py, pw, ph),
                );
            }
            if let Some(mrw) = self.move_resize_win {
                mrw(self.dpy, self.win, px, py, pw, ph);
            } else {
                (self.resize_win)(self.dpy, self.win, pw, ph);
            }
            if let Some((partial, legacy_strut)) = struts {
                if let Some(cp) = self.change_prop {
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
                        } else if let Some(dp) = self.delete_prop {
                            dp(self.dpy, self.win, self.atom_strut);
                        }
                    }
                }
            } else if self.dock_reserved
                && let Some(dp) = self.delete_prop
            {
                if self.atom_strut_partial != 0 {
                    dp(self.dpy, self.win, self.atom_strut_partial);
                }
                if self.atom_strut != 0 {
                    dp(self.dpy, self.win, self.atom_strut);
                }
            }
            (self.flush)(self.dpy);
            if let Some(s) = self.sync {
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
            && let Some(fc) = self.free_cursor
        {
            unsafe { fc(self.dpy, self.cur_cursor) };
            self.cur_cursor = 0;
        }
        let Some(shape) = x11_cursor_font_id(c) else {
            if let Some(uc) = self.undefine_cursor {
                unsafe {
                    uc(self.dpy, self.win);
                    (self.flush)(self.dpy);
                }
            }
            return;
        };
        if let (Some(cfc), Some(dc)) = (self.create_font_cursor, self.define_cursor) {
            let cid = unsafe { cfc(self.dpy, shape) };
            if cid != 0 {
                self.cur_cursor = cid;
                unsafe {
                    dc(self.dpy, self.win, cid);
                    (self.flush)(self.dpy);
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
        if let Some(shm) = self.shm_buf.take() {
            shm.destroy(self.dpy, self.flush, self.xcb.as_ref());
        }
        if !self.xic.is_null() {
            if let Some(dic) = self.destroy_ic {
                unsafe { dic(self.xic) };
            }
            self.xic = null_mut();
        }
        if !self.xim.is_null() {
            if let Some(cim) = self.close_im {
                unsafe { cim(self.xim) };
            }
            self.xim = null_mut();
        }
        if !self.ime_state.is_null() {
            unsafe {
                drop(Box::from_raw(self.ime_state));
            }
            self.ime_state = null_mut();
        }
        if self.cur_cursor != 0
            && let Some(fc) = self.free_cursor
        {
            unsafe { fc(self.dpy, self.cur_cursor) };
            self.cur_cursor = 0;
        }
        self.uninstall_xdnd_proxy();
        if self.xdnd_proxy_win != 0 {
            unsafe { (self.destroy_win)(self.dpy, self.xdnd_proxy_win) };
            self.xdnd_proxy_win = 0;
        }
        if self.dock_reserved
            && !win_already_destroyed
            && let Some(dp) = self.delete_prop
        {
            if self.atom_strut_partial != 0 {
                unsafe { dp(self.dpy, self.win, self.atom_strut_partial) };
            }
            if self.atom_strut != 0 {
                unsafe { dp(self.dpy, self.win, self.atom_strut) };
            }
        }
        if self.colormap != 0
            && let Some(fc) = opt_sym!(
                self.lib,
                "XFreeColormap",
                unsafe extern "C" fn(Ptr, c_ulong) -> c_int
            )
        {
            unsafe { fc(self.dpy, self.colormap) };
            self.colormap = 0;
        }
        unsafe {
            (self.free_gc)(self.dpy, self.gc);
            if !win_already_destroyed {
                (self.destroy_win)(self.dpy, self.win);
            }
            (self.close_dpy)(self.dpy);
            dlclose(self.lib);
        }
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
            decode_x11_clipboard_bytes(100, 8, "Hello \u{1F3B5}".as_bytes(), atoms).as_deref(),
            Some("Hello \u{1F3B5}")
        );
        assert_eq!(
            decode_x11_clipboard_bytes(101, 8, b"text/plain utf8", atoms).as_deref(),
            Some("text/plain utf8")
        );
        assert_eq!(
            decode_x11_clipboard_bytes(31, 8, b"Caf\xe9", atoms).as_deref(),
            Some("Caf\u{00E9}")
        );
        assert_eq!(
            decode_x11_clipboard_bytes(100, 8, &[0xFF, 0xFE, 0x80], atoms),
            None,
            "invalid UTF-8 must be rejected"
        );
        assert_eq!(
            decode_x11_clipboard_bytes(200, 8, b"\x89PNG\r\n", atoms),
            None,
            "image/png MIME type must be rejected"
        );
        assert_eq!(
            decode_x11_clipboard_bytes(100, 32, b"abcd", atoms),
            None,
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
        assert_eq!(incr.finish().as_deref(), Some("Hi \u{1F3B5}"));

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

        let mut win =
            X11Window::open_with_options(0, 64, 64, &super::super::WindowOpenOptions::default())
                .expect("open X11Window");
        let got = win.clipboard_get();
        done.store(true, Ordering::Release);
        let _ = handle.join();
        win.destroy();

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
        let k2k = win.keysym_to_keycode.expect("XKeysymToKeycode symbol");
        let shift_keycode = unsafe { k2k(win.dpy, 0xFFE1) } as u8;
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
}
