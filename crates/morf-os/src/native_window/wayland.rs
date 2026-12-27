//! Native Linux Wayland window backend (`libwayland-client.so.0` via `dlopen`).

use super::linux_sys::{
    POLLERR, POLLHUP, POLLIN, PollFd, Ptr, WakeFd, close, dlclose, dlopen, ftruncate, getpid, mmap,
    munmap, open, poll, poll_many_fds_detailed, poll_two_fds, syscall, unlink, x11_mods,
};
use super::wayland_input::{
    self, CLIPBOARD_MIMES, FileDrops, KeyRepeatState, Keyboard, PointerCursor, TextInputState,
    WlClipboardSource, clipboard_source_listener, read_clipboard_pipe, sweep_clipboard_sources,
};
use super::{
    NativeButton, NativeButtons, NativeCursor, NativeEvent, NativeInputQueue, NativeKey,
    NativeMods, RawSurfaceHandle, ResetReason, ScaleState, WindowError, apply_pointer_reset,
    rgba_to_bgra, wayland_button,
};
use rustix::event::epoll;
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::WpFractionalScaleV1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3::ZwpTextInputV3,
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
};

pub(super) const WL_MARSHAL_FLAG_DESTROY: u32 = 1;
pub(super) const WL_SHM_FORMAT_ARGB8888: u32 = 0;
pub(super) type WlMarshalFlagsFn =
    unsafe extern "C" fn(Ptr, u32, *const c_void, u32, u32, ...) -> Ptr;

linux_symbols! {
    #[derive(Copy, Clone)]
    pub(super) struct WaylandFns {
        required connect: unsafe extern "C" fn(*const c_char) -> Ptr = "wl_display_connect";
        optional connect_fd: unsafe extern "C" fn(c_int) -> Ptr = "wl_display_connect_to_fd";
        required disconnect: unsafe extern "C" fn(Ptr) = "wl_display_disconnect";
        required dispatch_pending: unsafe extern "C" fn(Ptr) -> c_int = "wl_display_dispatch_pending";
        required prepare_read: unsafe extern "C" fn(Ptr) -> c_int = "wl_display_prepare_read";
        required read_events: unsafe extern "C" fn(Ptr) -> c_int = "wl_display_read_events";
        required cancel_read: unsafe extern "C" fn(Ptr) = "wl_display_cancel_read";
        required flush: unsafe extern "C" fn(Ptr) -> c_int = "wl_display_flush";
        required get_fd: unsafe extern "C" fn(Ptr) -> c_int = "wl_display_get_fd";
        required pub(super) marshal_flags: WlMarshalFlagsFn = "wl_proxy_marshal_flags";
        required proxy_destroy: unsafe extern "C" fn(Ptr) = "wl_proxy_destroy";
        required pub(super) proxy_add_listener:
            unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int = "wl_proxy_add_listener";
        optional create_queue: unsafe extern "C" fn(Ptr) -> Ptr = "wl_display_create_queue";
        optional queue_destroy: unsafe extern "C" fn(Ptr) = "wl_event_queue_destroy";
        optional proxy_set_queue: unsafe extern "C" fn(Ptr, Ptr) = "wl_proxy_set_queue";
        optional proxy_create_wrapper: unsafe extern "C" fn(Ptr) -> Ptr = "wl_proxy_create_wrapper";
        optional proxy_wrapper_destroy: unsafe extern "C" fn(Ptr) = "wl_proxy_wrapper_destroy";
        optional dispatch_queue_pending:
            unsafe extern "C" fn(Ptr, Ptr) -> c_int = "wl_display_dispatch_queue_pending";
        optional prepare_read_queue:
            unsafe extern "C" fn(Ptr, Ptr) -> c_int = "wl_display_prepare_read_queue";
        required data registry_iface = "wl_registry_interface";
        required data compositor_iface = "wl_compositor_interface";
        required data shm_iface = "wl_shm_interface";
        required data pub(super) shm_pool_iface = "wl_shm_pool_interface";
        required data pub(super) buffer_iface = "wl_buffer_interface";
        required data callback_iface = "wl_callback_interface";
        required data surface_iface = "wl_surface_interface";
        required data subcompositor_iface = "wl_subcompositor_interface";
        required data subsurface_iface = "wl_subsurface_interface";
        required data seat_iface = "wl_seat_interface";
        required data pointer_iface = "wl_pointer_interface";
        required data keyboard_iface = "wl_keyboard_interface";
        required data touch_iface = "wl_touch_interface";
        optional data output_iface = "wl_output_interface";
        optional data region_iface = "wl_region_interface";
    }
}

#[repr(C)]
struct WlRegistryListener {
    global: unsafe extern "C" fn(Ptr, Ptr, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct WlBufferListener {
    release: unsafe extern "C" fn(Ptr, Ptr),
}
#[repr(C)]
struct WlCallbackListener {
    done: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct WlSeatListener {
    capabilities: unsafe extern "C" fn(Ptr, Ptr, u32),
    name: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
}
/// `wl_pointer` listener up to version 8 (`axis_value120`). `wl_seat` is clamped to `<= 8`.
#[repr(C)]
struct WlPointerListener {
    enter: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, i32, i32),
    leave: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr),
    motion: unsafe extern "C" fn(Ptr, Ptr, u32, i32, i32),
    button: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32),
    axis: unsafe extern "C" fn(Ptr, Ptr, u32, u32, i32),
    frame: unsafe extern "C" fn(Ptr, Ptr),
    axis_source: unsafe extern "C" fn(Ptr, Ptr, u32),
    axis_stop: unsafe extern "C" fn(Ptr, Ptr, u32, u32),
    axis_discrete: unsafe extern "C" fn(Ptr, Ptr, u32, i32),
    axis_value120: unsafe extern "C" fn(Ptr, Ptr, u32, i32),
}
/// `wl_touch` listener up to version 6 (`orientation`).
#[repr(C)]
struct WlTouchListener {
    down: unsafe extern "C" fn(Ptr, Ptr, u32, u32, Ptr, i32, i32, i32),
    up: unsafe extern "C" fn(Ptr, Ptr, u32, u32, i32),
    motion: unsafe extern "C" fn(Ptr, Ptr, u32, i32, i32, i32),
    frame: unsafe extern "C" fn(Ptr, Ptr),
    cancel: unsafe extern "C" fn(Ptr, Ptr),
    shape: unsafe extern "C" fn(Ptr, Ptr, i32, i32, i32),
    orientation: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
}
#[repr(C)]
struct WlKeyboardListener {
    keymap: unsafe extern "C" fn(Ptr, Ptr, u32, c_int, u32),
    enter: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr, Ptr),
    leave: unsafe extern "C" fn(Ptr, Ptr, u32, Ptr),
    key: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32),
    modifiers: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32, u32, u32),
    repeat_info: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
}
/// `zwp_text_input_v3` version 1 listener.
#[repr(C)]
struct ZwpTextInputV3Listener {
    enter: unsafe extern "C" fn(Ptr, Ptr, Ptr),
    leave: unsafe extern "C" fn(Ptr, Ptr, Ptr),
    preedit_string: unsafe extern "C" fn(Ptr, Ptr, *const c_char, i32, i32),
    commit_string: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    delete_surrounding_text: unsafe extern "C" fn(Ptr, Ptr, u32, u32),
    done: unsafe extern "C" fn(Ptr, Ptr, u32),
}

fn evdev_key(code: u32, shift: bool) -> (NativeKey, String) {
    let ch = |lo: char, hi: char| {
        let c = if shift { hi } else { lo };
        (NativeKey::Char(c), c.to_string())
    };
    match code {
        1 => (NativeKey::Escape, String::new()),
        14 => (NativeKey::Backspace, String::new()),
        15 => (NativeKey::Tab, String::new()),
        28 | 96 => (NativeKey::Enter, String::new()),
        57 => (NativeKey::Space, " ".into()),
        59..=68 => (NativeKey::F((code - 59 + 1) as u8), String::new()),
        87 => (NativeKey::F(11), String::new()),
        88 => (NativeKey::F(12), String::new()),
        102 => (NativeKey::Home, String::new()),
        103 => (NativeKey::Up, String::new()),
        104 => (NativeKey::PageUp, String::new()),
        105 => (NativeKey::Left, String::new()),
        106 => (NativeKey::Right, String::new()),
        107 => (NativeKey::End, String::new()),
        108 => (NativeKey::Down, String::new()),
        109 => (NativeKey::PageDown, String::new()),
        110 => (NativeKey::Insert, String::new()),
        111 => (NativeKey::Delete, String::new()),
        2..=11 => {
            let lo = b"1234567890"[(code - 2) as usize] as char;
            let hi = b"!@#$%^&*()"[(code - 2) as usize] as char;
            ch(lo, hi)
        }
        12 => ch('-', '_'),
        13 => ch('=', '+'),
        26 => ch('[', '{'),
        27 => ch(']', '}'),
        39 => ch(';', ':'),
        40 => ch('\'', '"'),
        41 => ch('`', '~'),
        43 => ch('\\', '|'),
        51 => ch(',', '<'),
        52 => ch('.', '>'),
        53 => ch('/', '?'),
        16..=25 => {
            let c = b"qwertyuiop"[(code - 16) as usize] as char;
            ch(c, c.to_ascii_uppercase())
        }
        30..=38 => {
            let c = b"asdfghjkl"[(code - 30) as usize] as char;
            ch(c, c.to_ascii_uppercase())
        }
        44..=50 => {
            let c = b"zxcvbnm"[(code - 44) as usize] as char;
            ch(c, c.to_ascii_uppercase())
        }
        _ => (NativeKey::Unknown(code), String::new()),
    }
}

pub(super) struct WlInputState {
    cursor: PointerCursor,
    keymap: Option<Keyboard>,
    axis: [f32; 2],
    steps: [Option<i32>; 2],
    value120: [Option<i32>; 2],
    cursor_manager: Ptr,
    pub(super) drops: FileDrops,
    proxy_destroy: unsafe extern "C" fn(Ptr),
    pub(super) surface: Ptr,
    pub(super) marshal_flags: WlMarshalFlagsFn,
    pub(super) proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
    pointer_iface: *const c_void,
    keyboard_iface: *const c_void,
    touch_iface: *const c_void,
    pointer: Ptr,
    keyboard: Ptr,
    touch: Ptr,
    /// The finger that acts as the pointer: the first one down. Others are ignored.
    finger: Option<i32>,
    text_input: Ptr,
    ime: TextInputState,
    repeat: KeyRepeatState,
    seat_ver: u32,
    ptr_on_self: bool,
    kb_on_self: bool,
    buttons_down: NativeButtons,
    px: f32,
    py: f32,
    pub(super) scale_state: ScaleState,
    pub(super) pending_preferred_scale: Option<f64>,
    pub(super) received_fractional_scale: bool,
    mods: NativeMods,
    last_serial: u32,
    pub(super) last_press_serial: u32,
    last_time: u32,
    pub(super) outbound_sources: Vec<*mut super::dnd_outbound::WlOutboundSource>,
    clipboard_sources: Vec<*mut WlClipboardSource>,
    pub(super) events: NativeInputQueue,
    pub(super) keys: crate::keys::KeyGate,
    raw_mods: u32,
    /// Interactive CSD fallback targets (`xdg_toplevel` & `wl_seat`) for compositors without SSD.
    xdg_toplevel: Ptr,
    seat: Ptr,
    csd_active: bool,
    csd_resizable: bool,
    csd_maximized_or_fullscreen: bool,
    logical_size: (f32, f32),
}

impl WlInputState {
    #[cfg(test)]
    pub(super) fn new_for_test(
        proxy_destroy: unsafe extern "C" fn(Ptr),
        marshal_flags: WlMarshalFlagsFn,
        proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
    ) -> Self {
        Self {
            cursor: PointerCursor::default(),
            keymap: None,
            axis: [0.0; 2],
            steps: [None; 2],
            value120: [None; 2],
            cursor_manager: null_mut(),
            drops: FileDrops::default(),
            proxy_destroy,
            surface: null_mut(),
            marshal_flags,
            proxy_add_listener,
            pointer_iface: null(),
            keyboard_iface: null(),
            touch_iface: null(),
            touch: null_mut(),
            finger: None,
            pointer: null_mut(),
            keyboard: null_mut(),
            text_input: null_mut(),
            ime: TextInputState::default(),
            repeat: KeyRepeatState::default(),
            seat_ver: 8,
            ptr_on_self: true,
            kb_on_self: false,
            buttons_down: NativeButtons::EMPTY,
            px: 0.0,
            py: 0.0,
            scale_state: ScaleState::new(1.0),
            pending_preferred_scale: None,
            received_fractional_scale: false,
            mods: NativeMods::default(),
            last_serial: 0,
            last_press_serial: 0,
            last_time: 0,
            outbound_sources: Vec::new(),
            clipboard_sources: Vec::new(),
            events: NativeInputQueue::new(),
            keys: crate::keys::KeyGate::default(),
            raw_mods: 0,
            xdg_toplevel: null_mut(),
            seat: null_mut(),
            csd_active: false,
            csd_resizable: false,
            csd_maximized_or_fullscreen: false,
            logical_size: (0.0, 0.0),
        }
    }

    pub(super) fn reset_input(&mut self, reason: ResetReason) {
        if reason.cancels_pointer() {
            let touch_active = self.finger.take().is_some();
            let _ = apply_pointer_reset(
                reason,
                &mut self.buttons_down,
                touch_active,
                &mut self.events,
            );
        }
        if reason.resets_keyboard() {
            self.repeat.clear();
            self.keys.clear_held();
            self.raw_mods = 0;
            self.mods = NativeMods::default();
            if let Some(keymap) = self.keymap.as_mut() {
                keymap.reset_compose();
            }
            self.ime.clear_active_preedit();
            self.ime.flush_into(&mut self.events);
        }
    }

    #[inline]
    pub(super) fn scale_f32(&self) -> f32 {
        self.scale_state.effective() as f32
    }

    pub(super) fn finish_outbound_drag_release(&mut self) {
        let had_primary = self.buttons_down.contains(NativeButton::Primary);
        let had_finger = self.finger.take().is_some();
        if had_primary || had_finger {
            self.buttons_down.remove(NativeButton::Primary);
            let s = self.scale_f32();
            let (x, y) = (self.px * s, self.py * s);
            self.events.push(NativeEvent::PointerUp(
                NativeButton::Primary,
                x,
                y,
                self.mods,
            ));
        }
    }

    pub(super) fn record_pointer_button(&mut self, serial: u32, time: u32, state: u32) {
        (self.last_serial, self.last_time) = (serial, time);
        if state == 1 {
            self.last_press_serial = serial;
            for &src in &self.outbound_sources {
                if !src.is_null() {
                    unsafe { (*src).retire() };
                }
            }
        }
    }

    fn apply_text_input_state(&mut self) {
        if self.text_input.is_null() || !self.ime.focused_on_self {
            return;
        }
        unsafe {
            if let Some(rect) = self.ime.cursor_rect {
                let coords = [
                    rect.x.round() as i32,
                    rect.y.round() as i32,
                    rect.width.round().max(1.0) as i32,
                    rect.height.round().max(1.0) as i32,
                ];
                if !self.ime.enabled {
                    (self.marshal_flags)(self.text_input, 1, null(), 1, 0); // enable
                    self.ime.enabled = true;
                    self.ime.last_sent_rect = None;
                }
                if self.ime.last_sent_rect != Some(coords) {
                    (self.marshal_flags)(
                        self.text_input,
                        6,
                        null(),
                        1,
                        0,
                        coords[0],
                        coords[1],
                        coords[2],
                        coords[3],
                    ); // set_cursor_rectangle
                    (self.marshal_flags)(self.text_input, 7, null(), 1, 0); // commit
                    self.ime.last_sent_rect = Some(coords);
                }
            } else if self.ime.enabled {
                (self.marshal_flags)(self.text_input, 2, null(), 1, 0); // disable
                (self.marshal_flags)(self.text_input, 7, null(), 1, 0); // commit
                self.ime.enabled = false;
                self.ime.last_sent_rect = None;
            }
        }
    }
}

/// Computes wheel delta `(dx, dy)` from Wayland `wl_pointer` frame accumulators with v8 `axis_value120` precedence.
pub(super) fn resolve_wayland_wheel_delta(
    axis: [f32; 2],
    steps: [Option<i32>; 2],
    value120: [Option<i32>; 2],
) -> Option<(f32, f32)> {
    let [y, x] = axis;
    let [dy, dx] = steps;
    let [v120_y, v120_x] = value120;
    if x == 0.0 && y == 0.0 && dx.is_none() && dy.is_none() && v120_x.is_none() && v120_y.is_none()
    {
        return None;
    }
    let rx = v120_x
        .map(|v| v as f32 / 120.0)
        .or_else(|| dx.map(|n| n as f32))
        .unwrap_or(x);
    let ry = v120_y
        .map(|v| v as f32 / 120.0)
        .or_else(|| dy.map(|n| n as f32))
        .unwrap_or(y);
    Some((rx, -ry))
}

unsafe extern "C" fn wl_ptr_enter(d: Ptr, pointer: Ptr, serial: u32, surf: Ptr, sx: i32, sy: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.ptr_on_self = surf == st.surface;
    if st.ptr_on_self {
        st.cursor.serial = serial;
        st.cursor.apply(st.marshal_flags, pointer, st.seat_ver);
        (st.px, st.py) = (sx as f32 / 256.0, sy as f32 / 256.0);
        let s = st.scale_f32();
        st.events.extend([
            NativeEvent::PointerEnter,
            NativeEvent::PointerMove(st.px * s, st.py * s, st.mods),
        ]);
    }
}
unsafe extern "C" fn wl_ptr_leave(d: Ptr, _: Ptr, _: u32, surf: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if surf == st.surface && st.ptr_on_self {
        st.ptr_on_self = false;
        st.events.push(NativeEvent::PointerLeave);
    }
}
unsafe extern "C" fn wl_ptr_motion(d: Ptr, _: Ptr, _: u32, sx: i32, sy: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.px = sx as f32 / 256.0;
    st.py = sy as f32 / 256.0;
    if st.ptr_on_self {
        let s = st.scale_f32();
        st.events
            .push(NativeEvent::PointerMove(st.px * s, st.py * s, st.mods));
    }
}
unsafe extern "C" fn wl_ptr_button(d: Ptr, _: Ptr, serial: u32, time: u32, btn: u32, state: u32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if !st.ptr_on_self {
        return;
    }
    st.record_pointer_button(serial, time, state);
    let Some(b) = wayland_button(btn) else {
        return;
    };
    if state == 1
        && serial != 0
        && st.csd_active
        && !st.xdg_toplevel.is_null()
        && !st.seat.is_null()
    {
        match b {
            NativeButton::Primary => {
                if st.mods.alt {
                    // Alt+Left-drag interactive move fallback when CSD is active.
                    unsafe {
                        (st.marshal_flags)(st.xdg_toplevel, 5, null(), 1, 0, st.seat, serial)
                    };
                    return;
                }
                if st.csd_resizable
                    && !st.csd_maximized_or_fullscreen
                    && let WaylandCsdHit::Resize(edge) = hit_test_wayland_csd(
                        st.px,
                        st.py,
                        st.logical_size.0,
                        st.logical_size.1,
                        true,
                        WAYLAND_CSD_BORDER_PX,
                        0.0,
                    )
                {
                    unsafe {
                        (st.marshal_flags)(
                            st.xdg_toplevel,
                            6,
                            null(),
                            1,
                            0,
                            st.seat,
                            serial,
                            edge.wire_bits(),
                        )
                    };
                    return;
                }
            }
            NativeButton::Secondary if st.mods.alt => {
                // Alt+Right-click window menu fallback when CSD is active.
                unsafe {
                    (st.marshal_flags)(
                        st.xdg_toplevel,
                        4,
                        null(),
                        1,
                        0,
                        st.seat,
                        serial,
                        st.px.round() as i32,
                        st.py.round() as i32,
                    )
                };
                return;
            }
            _ => {}
        }
    }
    let s = st.scale_f32();
    let (x, y) = (st.px * s, st.py * s);
    if b == NativeButton::Primary && state == 1 && st.buttons_down.contains(NativeButton::Primary) {
        st.events
            .push(NativeEvent::PointerUp(NativeButton::Primary, x, y, st.mods));
    }
    st.buttons_down.set(b, state == 1);
    if state == 1 {
        st.events.push(NativeEvent::PointerDown(b, x, y, st.mods));
    } else {
        st.events.push(NativeEvent::PointerUp(b, x, y, st.mods));
    }
}
unsafe extern "C" fn wl_ptr_axis(d: Ptr, _: Ptr, _: u32, axis: u32, val: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if st.ptr_on_self && axis < 2 {
        st.axis[axis as usize] += (val as f32 / 256.0) / 10.0;
        if st.seat_ver < 5 {
            unsafe { wl_ptr_frame(d, null_mut()) };
        }
    }
}
unsafe extern "C" fn wl_ptr_frame(d: Ptr, _: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    let axis = std::mem::take(&mut st.axis);
    let steps = std::mem::take(&mut st.steps);
    let value120 = std::mem::take(&mut st.value120);
    if st.ptr_on_self
        && let Some((dx, dy)) = resolve_wayland_wheel_delta(axis, steps, value120)
    {
        st.events.push(NativeEvent::Wheel(dx, dy, st.mods));
    }
}
unsafe extern "C" fn wl_ptr_axis_src(_: Ptr, _: Ptr, _: u32) {}
unsafe extern "C" fn wl_ptr_axis_stop(_: Ptr, _: Ptr, _: u32, _: u32) {}
unsafe extern "C" fn wl_ptr_axis_disc(d: Ptr, _: Ptr, axis: u32, steps: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if let Some(delta) = st.steps.get_mut(axis as usize) {
        *delta = Some(delta.unwrap_or(0).saturating_add(steps));
    }
}
unsafe extern "C" fn wl_ptr_axis_value120(d: Ptr, _: Ptr, axis: u32, value120: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if let Some(delta) = st.value120.get_mut(axis as usize) {
        *delta = Some(delta.unwrap_or(0).saturating_add(value120));
    }
}
static WL_POINTER_LISTENER: WlPointerListener = WlPointerListener {
    enter: wl_ptr_enter,
    leave: wl_ptr_leave,
    motion: wl_ptr_motion,
    button: wl_ptr_button,
    axis: wl_ptr_axis,
    frame: wl_ptr_frame,
    axis_source: wl_ptr_axis_src,
    axis_stop: wl_ptr_axis_stop,
    axis_discrete: wl_ptr_axis_disc,
    axis_value120: wl_ptr_axis_value120,
};

unsafe extern "C" fn wl_kb_keymap(d: Ptr, _: Ptr, format: u32, fd: c_int, size: u32) {
    use std::os::fd::FromRawFd;
    if fd < 0 {
        return;
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.keymap = if format == 1 {
        Keyboard::read(file, size)
    } else {
        None
    };
}
unsafe extern "C" fn wl_kb_enter(d: Ptr, _: Ptr, _: u32, surf: Ptr, _: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.kb_on_self = surf == st.surface;
    if st.kb_on_self {
        st.events.push(NativeEvent::FocusChanged(true));
        if st.mods != NativeMods::default() {
            st.events.push(NativeEvent::ModifiersChanged(st.mods));
        }
    }
}
unsafe extern "C" fn wl_kb_leave(d: Ptr, _: Ptr, _: u32, surf: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if surf == st.surface && st.kb_on_self {
        st.kb_on_self = false;
        st.reset_input(ResetReason::FocusLost);
        st.events.push(NativeEvent::FocusChanged(false));
    }
}
unsafe extern "C" fn wl_kb_key(d: Ptr, _: Ptr, serial: u32, time: u32, key: u32, state: u32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if !st.kb_on_self {
        return;
    }
    (st.last_serial, st.last_time) = (serial, time);
    let pressed = state == 1 || state == 2;
    let is_repeat = state == 2;
    let allow_compose = st.keys.accepts_text();
    let (resolved_k, text, is_composing) = st.keymap.as_mut().map_or_else(
        || {
            let (k, t) = evdev_key(key, st.mods.shift);
            (k, if pressed { t } else { String::new() }, false)
        },
        |keymap| keymap.key_event(key, pressed, allow_compose),
    );
    let (admitted, k) = if pressed && is_composing {
        (st.keys.admit_composing(key, is_repeat), resolved_k)
    } else {
        st.keys
            .admit_and_resolve_key(Some(key), resolved_k, &text, st.mods, pressed, is_repeat)
    };
    if !admitted {
        st.repeat.disarm(key);
        let sym = st.keymap.as_ref().map_or(0, |keymap| keymap.sym(key));
        st.events.push(NativeEvent::KeyPassed {
            key: k,
            mods: st.mods,
            pressed,
            xkb: Some([key.saturating_add(8), sym, st.raw_mods]),
        });
        return;
    }
    if pressed {
        if !is_repeat {
            let repeatable = !is_composing
                && st
                    .keymap
                    .as_ref()
                    .map_or(!matches!(k, NativeKey::Unknown(_)), |km| {
                        km.key_repeats(key)
                    });
            if repeatable {
                st.repeat.arm(key, k, text.clone(), Instant::now());
            } else {
                st.repeat.disarm(key);
            }
        }
        st.events.push(NativeEvent::KeyDown {
            key: k,
            code: crate::keys::physical_key_from_evdev(key),
            text,
            mods: st.mods,
            repeat: is_repeat,
        });
    } else {
        st.repeat.disarm(key);
        st.events.push(NativeEvent::KeyUp {
            key: k,
            code: crate::keys::physical_key_from_evdev(key),
            mods: st.mods,
        });
    }
}
unsafe extern "C" fn wl_kb_mods(
    d: Ptr,
    _: Ptr,
    _: u32,
    dep: u32,
    lat: u32,
    locked: u32,
    group: u32,
) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    let prev_mods = st.mods;
    st.raw_mods = dep | lat | locked;
    st.mods = if let Some(keymap) = &mut st.keymap {
        keymap.update(dep, lat, locked, group)
    } else {
        x11_mods((dep | lat) as i32)
    };
    if st.kb_on_self && st.mods != prev_mods {
        st.events.push(NativeEvent::ModifiersChanged(st.mods));
    }
}
unsafe extern "C" fn wl_kb_repeat(d: Ptr, _: Ptr, rate: i32, delay: i32) {
    if d.is_null() {
        return;
    }
    unsafe { &mut *d.cast::<WlInputState>() }
        .repeat
        .set_info(rate, delay);
}
static WL_KEYBOARD_LISTENER: WlKeyboardListener = WlKeyboardListener {
    keymap: wl_kb_keymap,
    enter: wl_kb_enter,
    leave: wl_kb_leave,
    key: wl_kb_key,
    modifiers: wl_kb_mods,
    repeat_info: wl_kb_repeat,
};

unsafe extern "C" fn ti_enter(d: Ptr, _: Ptr, surf: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.ime.on_enter(surf == st.surface);
    st.ime.flush_into(&mut st.events);
    st.apply_text_input_state();
}
unsafe extern "C" fn ti_leave(d: Ptr, _: Ptr, surf: Ptr) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    if surf == st.surface || st.ime.focused_on_self {
        st.ime.on_leave();
        st.ime.flush_into(&mut st.events);
    }
}
unsafe extern "C" fn ti_preedit(d: Ptr, _: Ptr, text: *const c_char, _: i32, _: i32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    let s = (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    });
    st.ime.on_preedit(s);
}
unsafe extern "C" fn ti_commit(d: Ptr, _: Ptr, text: *const c_char) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    let s = (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    });
    st.ime.on_commit(s);
}
unsafe extern "C" fn ti_delete_surrounding(_: Ptr, _: Ptr, _: u32, _: u32) {}
unsafe extern "C" fn ti_done(d: Ptr, _: Ptr, _: u32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    st.ime.on_done();
    st.ime.flush_into(&mut st.events);
}
static ZWP_TEXT_INPUT_V3_LISTENER: ZwpTextInputV3Listener = ZwpTextInputV3Listener {
    enter: ti_enter,
    leave: ti_leave,
    preedit_string: ti_preedit,
    commit_string: ti_commit,
    delete_surrounding_text: ti_delete_surrounding,
    done: ti_done,
};

unsafe extern "C" fn wl_seat_caps(d: Ptr, seat: Ptr, caps: u32) {
    if d.is_null() {
        return;
    }
    let st = unsafe { &mut *d.cast::<WlInputState>() };
    // SAFETY: `seat` is live for the length of its own event.
    unsafe { st.sync_touch(d, seat, (caps & 4) != 0) };
    if (caps & 1) != 0 && st.pointer.is_null() {
        let p = unsafe {
            (st.marshal_flags)(seat, 0, st.pointer_iface, st.seat_ver, 0, null::<c_void>())
        };
        if !p.is_null() {
            st.pointer = p;
            st.cursor.attach(st.marshal_flags, st.cursor_manager, p);
            let lp = (&WL_POINTER_LISTENER as *const WlPointerListener).cast::<*const c_void>();
            unsafe { (st.proxy_add_listener)(p, lp, d) };
        }
    }
    if (caps & 1) == 0 && !st.pointer.is_null() {
        st.cursor.detach(st.marshal_flags);
        unsafe {
            if st.seat_ver >= 3 {
                (st.marshal_flags)(st.pointer, 1, null(), st.seat_ver, WL_MARSHAL_FLAG_DESTROY);
            } else {
                (st.proxy_destroy)(st.pointer);
            }
        }
        st.pointer = null_mut();
        st.reset_input(ResetReason::PointerLost);
        if std::mem::take(&mut st.ptr_on_self) {
            st.events.push(NativeEvent::PointerLeave);
        }
    }
    if (caps & 2) != 0 && st.keyboard.is_null() {
        let k = unsafe {
            (st.marshal_flags)(seat, 1, st.keyboard_iface, st.seat_ver, 0, null::<c_void>())
        };
        if !k.is_null() {
            st.keyboard = k;
            let lk = (&WL_KEYBOARD_LISTENER as *const WlKeyboardListener).cast::<*const c_void>();
            unsafe { (st.proxy_add_listener)(k, lk, d) };
        }
    }
    if (caps & 2) == 0 && !st.keyboard.is_null() {
        unsafe {
            if st.seat_ver >= 3 {
                (st.marshal_flags)(st.keyboard, 0, null(), st.seat_ver, WL_MARSHAL_FLAG_DESTROY);
            } else {
                (st.proxy_destroy)(st.keyboard);
            }
        }
        st.keyboard = null_mut();
        st.keymap = None;
        st.reset_input(ResetReason::KeyboardLost);
        if std::mem::take(&mut st.kb_on_self) {
            st.events.push(NativeEvent::FocusChanged(false));
        }
    }
}
impl WlInputState {
    /// Follows the seat gaining or losing a touch screen. `data` is the listener's own pointer to `self`.
    unsafe fn sync_touch(&mut self, data: Ptr, seat: Ptr, present: bool) {
        if present && self.touch.is_null() {
            // SAFETY: `seat` is the live proxy whose event is being handled.
            let t = unsafe {
                (self.marshal_flags)(
                    seat,
                    2,
                    self.touch_iface,
                    self.seat_ver,
                    0,
                    null::<c_void>(),
                )
            };
            if !t.is_null() {
                self.touch = t;
                let lt = (&WL_TOUCH_LISTENER as *const WlTouchListener).cast::<*const c_void>();
                // SAFETY: the listener is static and `data` outlives the proxy, which is destroyed first.
                unsafe { (self.proxy_add_listener)(t, lt, data) };
            }
        } else if !present && !self.touch.is_null() {
            self.cancel_finger();
            // SAFETY: `touch` is live and forgotten right after.
            unsafe {
                if self.seat_ver >= 3 {
                    (self.marshal_flags)(
                        self.touch,
                        0,
                        null(),
                        self.seat_ver,
                        WL_MARSHAL_FLAG_DESTROY,
                    );
                } else {
                    (self.proxy_destroy)(self.touch);
                }
            }
            self.touch = null_mut();
        }
    }

    fn finger_at(&mut self, x: i32, y: i32) -> (f32, f32) {
        (self.px, self.py) = (x as f32 / 256.0, y as f32 / 256.0);
        let s = self.scale_f32();
        (self.px * s, self.py * s)
    }

    /// The compositor took the touch over, for a gesture of its own.
    fn cancel_finger(&mut self) {
        if self.finger.take().is_some() {
            self.events
                .extend([NativeEvent::PointerCancel, NativeEvent::PointerLeave]);
        }
    }

    /// Ends the finger's press. Nothing hovers after a finger is gone.
    fn lift_finger(&mut self) {
        if self.finger.take().is_some() {
            let s = self.scale_f32();
            let (x, y) = (self.px * s, self.py * s);
            self.events.extend([
                NativeEvent::PointerUp(NativeButton::Primary, x, y, self.mods),
                NativeEvent::PointerLeave,
            ]);
        }
    }
}

unsafe extern "C" fn wl_touch_down(
    d: Ptr,
    _: Ptr,
    serial: u32,
    time: u32,
    surf: Ptr,
    id: i32,
    x: i32,
    y: i32,
) {
    // SAFETY: `d` is the window's input state, which outlives this proxy.
    let Some(st) = (unsafe { d.cast::<WlInputState>().as_mut() }) else {
        return;
    };
    if surf != st.surface || st.finger.is_some() {
        return;
    }
    st.finger = Some(id);
    st.record_pointer_button(serial, time, 1);
    let (x, y) = st.finger_at(x, y);
    st.events.extend([
        NativeEvent::PointerEnter,
        NativeEvent::PointerMove(x, y, st.mods),
        NativeEvent::PointerDown(NativeButton::Primary, x, y, st.mods),
    ]);
}
unsafe extern "C" fn wl_touch_up(d: Ptr, _: Ptr, serial: u32, time: u32, id: i32) {
    // SAFETY: as in `wl_touch_down`.
    if let Some(st) = unsafe { d.cast::<WlInputState>().as_mut() }
        && st.finger == Some(id)
    {
        st.record_pointer_button(serial, time, 0);
        st.lift_finger();
    }
}
unsafe extern "C" fn wl_touch_motion(d: Ptr, _: Ptr, _: u32, id: i32, x: i32, y: i32) {
    // SAFETY: as in `wl_touch_down`.
    if let Some(st) = unsafe { d.cast::<WlInputState>().as_mut() }
        && st.finger == Some(id)
    {
        let (x, y) = st.finger_at(x, y);
        st.events.push(NativeEvent::PointerMove(x, y, st.mods));
    }
}
unsafe extern "C" fn wl_touch_cancel(d: Ptr, _: Ptr) {
    // SAFETY: as in `wl_touch_down`.
    if let Some(st) = unsafe { d.cast::<WlInputState>().as_mut() } {
        st.cancel_finger();
    }
}
unsafe extern "C" fn wl_touch_frame(_: Ptr, _: Ptr) {}
unsafe extern "C" fn wl_touch_shape(_: Ptr, _: Ptr, _: i32, _: i32, _: i32) {}
unsafe extern "C" fn wl_touch_orientation(_: Ptr, _: Ptr, _: i32, _: i32) {}
static WL_TOUCH_LISTENER: WlTouchListener = WlTouchListener {
    down: wl_touch_down,
    up: wl_touch_up,
    motion: wl_touch_motion,
    frame: wl_touch_frame,
    cancel: wl_touch_cancel,
    shape: wl_touch_shape,
    orientation: wl_touch_orientation,
};

unsafe extern "C" fn wl_seat_name(_: Ptr, _: Ptr, _: *const c_char) {}
static WL_SEAT_LISTENER: WlSeatListener = WlSeatListener {
    capabilities: wl_seat_caps,
    name: wl_seat_name,
};

struct ShmSlotRelease {
    busy: AtomicBool,
    backpressure_waiting: Arc<AtomicBool>,
    redraw_ready: Arc<AtomicBool>,
    wake: Arc<WakeFd>,
}

unsafe extern "C" fn wl_buffer_release(data: Ptr, _buffer: Ptr) {
    if !data.is_null() {
        let rel = unsafe { &*data.cast::<ShmSlotRelease>() };
        rel.busy.store(false, Ordering::Release);
        if rel.backpressure_waiting.swap(false, Ordering::AcqRel) {
            rel.redraw_ready.store(true, Ordering::Release);
            rel.wake.wake();
        }
    }
}
static WL_BUFFER_LISTENER: WlBufferListener = WlBufferListener {
    release: wl_buffer_release,
};

/// Tracks an in-flight `wl_surface::frame` compositor `VSync` callback.
struct WlFrameCallbackState {
    proxy_destroy: unsafe extern "C" fn(Ptr),
    pending_cb: Ptr,
    done_seq: u64,
    last_time_ms: u32,
    frame_ready: bool,
}

impl WlFrameCallbackState {
    fn new(proxy_destroy: unsafe extern "C" fn(Ptr)) -> Self {
        Self {
            proxy_destroy,
            pending_cb: null_mut(),
            done_seq: 0,
            last_time_ms: 0,
            frame_ready: false,
        }
    }

    fn cleanup(&mut self) {
        if !self.pending_cb.is_null() {
            let cb = std::mem::replace(&mut self.pending_cb, null_mut());
            unsafe { (self.proxy_destroy)(cb) };
        }
        self.frame_ready = false;
    }
}

unsafe extern "C" fn wl_frame_callback_done(data: Ptr, cb: Ptr, time_ms: u32) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlFrameCallbackState>() };
    if st.pending_cb == cb {
        st.pending_cb = null_mut();
    }
    st.last_time_ms = time_ms;
    st.done_seq = st.done_seq.wrapping_add(1);
    st.frame_ready = true;
    if !cb.is_null() {
        unsafe { (st.proxy_destroy)(cb) };
    }
}
static WL_CALLBACK_LISTENER: WlCallbackListener = WlCallbackListener {
    done: wl_frame_callback_done,
};

/// Builds a multiplexed `CLOEXEC` epoll fd watching the Wayland socket (`EventData(0)`)
/// and `WakeFd` `eventfd` (`EventData(1)`) so embedded host event loops wake immediately
/// on both compositor events (`wl_callback::done`, input) and audio/parameter-thread wakes.
fn create_event_epoll(wl_fd: c_int, wake_fd: c_int) -> Option<OwnedFd> {
    if wl_fd < 0 {
        return None;
    }
    let ep = epoll::create(epoll::CreateFlags::CLOEXEC).ok()?;
    let wl = unsafe { BorrowedFd::borrow_raw(wl_fd) };
    epoll::add(&ep, wl, epoll::EventData::new_u64(0), epoll::EventFlags::IN).ok()?;
    if wake_fd >= 0 {
        let wf = unsafe { BorrowedFd::borrow_raw(wake_fd) };
        let _ = epoll::add(&ep, wf, epoll::EventData::new_u64(1), epoll::EventFlags::IN);
    }
    Some(ep)
}

#[repr(C)]
struct WlMessage {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const WlInterface,
}
#[repr(C)]
struct WlInterface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const WlMessage,
    event_count: c_int,
    events: *const WlMessage,
}
unsafe impl Sync for WlMessage {}
unsafe impl Sync for WlInterface {}

pub(super) fn protocol_interface<P: wayland_client::Proxy>() -> *const c_void {
    P::interface()
        .c_ptr
        .map_or(null(), |interface| std::ptr::from_ref(interface).cast())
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
custom_interface!(CLAP_EMBED_IFACE, c"clap_surface_embedding_v1", [c"destroy" => c"", c"get_embedded_surface" => c"nos"], []);
custom_interface!(CLAP_EMBEDDED_IFACE, c"clap_embedded_surface_v1", [c"destroy" => c"", c"get_parent_surface" => c"n", c"get_parent_toplevel" => c"n"], [c"position" => c"ii", c"closed" => c""]);
custom_interface!(KDE_BLUR_MGR_IFACE, c"org_kde_kwin_blur_manager", [c"create" => c"no", c"unset" => c"o"], []);
custom_interface!(KDE_BLUR_IFACE, c"org_kde_kwin_blur", [c"commit" => c"", c"set_region" => c"?o", c"release" => c""], []);

#[repr(C)]
struct XdgWmBaseListener {
    ping: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct XdgSurfaceListener {
    configure: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct XdgToplevelListener {
    configure: unsafe extern "C" fn(Ptr, Ptr, i32, i32, Ptr),
    close: unsafe extern "C" fn(Ptr, Ptr),
    configure_bounds: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
    wm_capabilities: unsafe extern "C" fn(Ptr, Ptr, Ptr),
}
#[repr(C)]
struct WlArray {
    size: usize,
    alloc: usize,
    data: Ptr,
}
#[repr(C)]
struct ZxdgToplevelDecorationListener {
    configure: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct ClapEmbeddedListener {
    position: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
    closed: unsafe extern "C" fn(Ptr, Ptr),
}
#[repr(C)]
struct ExtBgMgrListener {
    capabilities: unsafe extern "C" fn(Ptr, Ptr, u32),
}
#[repr(C)]
struct WlOutputListener {
    geometry:
        unsafe extern "C" fn(Ptr, Ptr, i32, i32, i32, i32, i32, *const c_char, *const c_char, i32),
    mode: unsafe extern "C" fn(Ptr, Ptr, u32, i32, i32, i32),
    done: unsafe extern "C" fn(Ptr, Ptr),
    scale: unsafe extern "C" fn(Ptr, Ptr, i32),
    name: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    description: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
}
#[repr(C)]
struct ZxdgOutputListener {
    logical_position: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
    logical_size: unsafe extern "C" fn(Ptr, Ptr, i32, i32),
    done: unsafe extern "C" fn(Ptr, Ptr),
    name: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
    description: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
}
#[repr(C)]
struct ZwlrLayerSurfaceListener {
    configure: unsafe extern "C" fn(Ptr, Ptr, u32, u32, u32),
    closed: unsafe extern "C" fn(Ptr, Ptr),
}
#[repr(C)]
struct XdgActTokenListener {
    done: unsafe extern "C" fn(Ptr, Ptr, *const c_char),
}
#[repr(C)]
struct WlSurfaceListener {
    enter: unsafe extern "C" fn(Ptr, Ptr, Ptr),
    leave: unsafe extern "C" fn(Ptr, Ptr, Ptr),
}
#[repr(C)]
struct WpFracScaleListener {
    preferred_scale: unsafe extern "C" fn(Ptr, Ptr, u32),
}

pub(super) fn layer_physical_size((cw, ch): (u32, u32), scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    };
    (
        (f64::from(cw) * s).round().max(1.0) as u32,
        (f64::from(ch) * s).round().max(1.0) as u32,
    )
}
pub(super) fn emit_preferred_scale_and_layer_resize(
    out: &mut Vec<NativeEvent>,
    ev_start: usize,
    scale: f64,
    layer_configured: Option<(u32, u32)>,
) {
    if !out[ev_start..]
        .iter()
        .any(|e| matches!(e, NativeEvent::ScaleChanged(v) if (*v - scale).abs() <= 1e-4))
    {
        out.push(NativeEvent::ScaleChanged(scale));
    }
    if let Some(cfg) = layer_configured {
        let (pw, ph) = layer_physical_size(cfg, scale);
        if out[ev_start..].last() != Some(&NativeEvent::Resize(pw, ph)) {
            out.push(NativeEvent::Resize(pw, ph));
        }
    }
}
pub(super) fn effective_wayland_dock_edge(
    dock_reserved: bool,
    dock_options: Option<&crate::shell::DockOptions>,
) -> Option<crate::shell::DockEdge> {
    dock_reserved
        .then(|| dock_options.map(|d| d.edge))
        .flatten()
}
pub(super) fn fallback_dock_surface_size(
    edge: crate::shell::DockEdge,
    logical_thickness_px: u32,
    scale: f64,
    cur_size: (u32, u32),
) -> (u32, u32) {
    let pt = super::dock::scale_dock_thickness_px(logical_thickness_px, scale);
    match edge {
        crate::shell::DockEdge::Left | crate::shell::DockEdge::Right => (pt, cur_size.1.max(1)),
        crate::shell::DockEdge::Top | crate::shell::DockEdge::Bottom => (cur_size.0.max(1), pt),
    }
}
pub(super) fn wayland_surface_logical_extent(buf_w: u32, buf_h: u32, scale: f64) -> (i32, i32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    };
    let lw = (f64::from(buf_w.max(1)) / s)
        .round()
        .max(1.0)
        .min(f64::from(i32::MAX / 4)) as i32;
    let lh = (f64::from(buf_h.max(1)) / s)
        .round()
        .max(1.0)
        .min(f64::from(i32::MAX / 4)) as i32;
    (lw, lh)
}
pub(super) fn surface_scale_plan(
    buf_w: u32,
    buf_h: u32,
    scale: f64,
    has_viewport: bool,
    compositor_ver: u32,
) -> (Option<i32>, Option<(i32, i32)>) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    };
    if has_viewport {
        (
            (compositor_ver >= 3).then_some(1),
            Some(wayland_surface_logical_extent(buf_w, buf_h, s)),
        )
    } else {
        // Without `wp_viewporter`, Wayland requires `buffer_width % buffer_scale == 0`
        // and `buffer_height % buffer_scale == 0` on `wl_surface.commit`; otherwise the
        // compositor terminates the client with `wl_surface::invalid_size`.
        // Only exact integer scales (`1.0`, `2.0`, `3.0`, ...) can use `buffer_scale > 1`
        // reliably; rounding fractional scales (`1.5` -> `2`) would oscillate `buffer_scale`
        // between `2` and `1` across consecutive even/odd dimensions and double the logical
        // surface extent during live resize.
        let w = buf_w.max(1);
        let h = buf_h.max(1);
        let rounded = s.round().max(1.0);
        let is_exact_int = (s - rounded).abs() <= 1e-3;
        let bs = if is_exact_int {
            let target = rounded as u32;
            if w.is_multiple_of(target) && h.is_multiple_of(target) {
                target as i32
            } else {
                1
            }
        } else {
            1
        };
        ((compositor_ver >= 3).then_some(bs), None)
    }
}
pub(super) fn plan_backdrop_region(
    granted: crate::Backdrop,
    buf_w: u32,
    buf_h: u32,
    scale: f64,
    cached: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    if granted == crate::Backdrop::Translucent {
        return None;
    }
    let next = wayland_surface_logical_extent(buf_w, buf_h, scale);
    (cached != Some(next)).then_some(next)
}

unsafe extern "C" fn wp_frac_preferred_scale(data: Ptr, _: Ptr, scale: u32) {
    if data.is_null() || scale == 0 {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlInputState>() };
    st.received_fractional_scale = true;
    let s = (f64::from(scale) / 120.0).clamp(0.25, 8.0);
    if let Some(eff) = st.scale_state.on_os_scale(s, 1e-4) {
        st.pending_preferred_scale = Some(eff);
        st.events.push(NativeEvent::ScaleChanged(eff));
    }
}

/// Async Wayland surface readiness state machine.
///
/// Replaces blocking synchronous `wl_display_roundtrip` waits after `xdg_surface` /
/// `zwlr_layer_surface_v1` creation so a stalled compositor cannot freeze the DAW UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandSurfaceReadiness {
    /// Surface is ready for buffer attach/commit (`wl_subsurface`, `clap_embedded`, or configured shell surface).
    Ready,
    /// Shell surface sent its initial empty `wl_surface::commit` + non-blocking flush and awaits
    /// the compositor's first `configure` event before attaching a buffer.
    AwaitingInitialConfigure,
}

impl WaylandSurfaceReadiness {
    #[must_use]
    pub(super) const fn can_commit_buffer(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Transitions `AwaitingInitialConfigure -> Ready` when the compositor's first configure arrives.
    /// Returns `true` when transitioning so the caller emits `NativeEvent::Expose`.
    pub(super) fn on_configure(&mut self, configured: bool) -> bool {
        if configured && matches!(self, Self::AwaitingInitialConfigure) {
            *self = Self::Ready;
            true
        } else {
            false
        }
    }

    /// Resets a shell surface back to `AwaitingInitialConfigure` after an unmap (`set_visible(false)`).
    ///
    /// Per `xdg-shell` / `wlr-layer-shell`, committing a null buffer unmaps the surface, and
    /// remapping MUST send a fresh empty `wl_surface::commit` and await a new `configure` +
    /// `ack_configure` before attaching any CPU (`wl_shm`) or GPU (Vulkan) buffer.
    pub(super) fn reset_for_remap(&mut self) {
        *self = Self::AwaitingInitialConfigure;
    }
}

/// Protocol action returned by [`wayland_set_visible_transition`] for `set_visible`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandVisibilityAction {
    /// Attach a null buffer and commit to unmap the surface.
    Unmap,
    /// Send an empty `wl_surface::commit` (no buffer) and wait for a fresh `configure`.
    RequestRemapConfigure,
    /// Non-shell subsurface or already-configured surface: safe to reattach/expose.
    ReattachOrExpose,
}

pub(super) fn wayland_set_visible_transition(
    readiness: &mut WaylandSurfaceReadiness,
    xdg_configured: &mut bool,
    requires_shell_configure: bool,
    visible: bool,
) -> WaylandVisibilityAction {
    if !visible {
        if requires_shell_configure {
            readiness.reset_for_remap();
            *xdg_configured = false;
        }
        WaylandVisibilityAction::Unmap
    } else if requires_shell_configure {
        if !readiness.can_commit_buffer() {
            *xdg_configured = false;
            WaylandVisibilityAction::RequestRemapConfigure
        } else {
            WaylandVisibilityAction::ReattachOrExpose
        }
    } else {
        WaylandVisibilityAction::ReattachOrExpose
    }
}

/// Ordered Wayland teardown phases enforced by [`WaylandWindow::destroy`] and struct drop order.
///
/// Proxies whose listeners hold raw pointers to `WlInputState` or `WlXdgState` (including
/// `wl_surface` / `wl_subsurface`) MUST be destroyed before freeing those heap allocations,
/// and all child proxies MUST be destroyed before `wl_event_queue`, `wl_display`, and `dlclose`.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandTeardownPhase {
    ShmSlots,
    RegistryAndRegState,
    SeatInputChildren,
    ShellAndExtensionProxies,
    FrameCallback,
    SurfaceAndSubsurface,
    BoxedXdgAndInputState,
    CoreGlobals,
    EventQueue,
    DisplayDisconnect,
    LibraryClose,
}

/// Logical border thickness (in points) for interactive CSD resize hit areas on Wayland.
pub(super) const WAYLAND_CSD_BORDER_PX: f32 = 6.0;

/// Effective decoration mode negotiated for a standalone Wayland `xdg_toplevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandDecorationMode {
    /// Client-Side Decorations (no `zxdg_decoration_manager_v1` or compositor forced `client_side`).
    ClientSide,
    /// Server-Side Decorations (`zxdg_toplevel_decoration_v1::mode::server_side`).
    ServerSide,
}

/// Pure state machine for `zxdg_decoration_manager_v1` SSD/CSD negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WaylandDecorationState {
    manager_available: bool,
    requested: WaylandDecorationMode,
    configured: Option<WaylandDecorationMode>,
}

impl WaylandDecorationState {
    pub(super) const fn new(manager_available: bool, request_ssd: bool) -> Self {
        Self {
            manager_available,
            requested: if manager_available && request_ssd {
                WaylandDecorationMode::ServerSide
            } else {
                WaylandDecorationMode::ClientSide
            },
            configured: None,
        }
    }

    /// Processes a `zxdg_toplevel_decoration_v1::configure(mode)` event (`1=client_side`, `2=server_side`).
    pub(super) fn on_compositor_configure(&mut self, raw_mode: u32) -> WaylandDecorationMode {
        let mode = match raw_mode {
            2 => WaylandDecorationMode::ServerSide,
            _ => WaylandDecorationMode::ClientSide,
        };
        self.configured = Some(mode);
        mode
    }

    /// Returns the effective decoration mode (compositor configure is authoritative once received).
    #[must_use]
    pub(super) const fn effective(&self) -> WaylandDecorationMode {
        match self.configured {
            Some(mode) => mode,
            None => {
                if self.manager_available {
                    self.requested
                } else {
                    WaylandDecorationMode::ClientSide
                }
            }
        }
    }

    /// Returns `true` when CSD fallback chrome/interactive resize-edge handling should be active.
    #[must_use]
    pub(super) const fn needs_csd_chrome(&self) -> bool {
        matches!(self.effective(), WaylandDecorationMode::ClientSide)
    }
}

/// Valid `xdg_toplevel::resize_edge` bitmask values (`xdg-shell.xml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum WaylandResizeEdge {
    Top = 1,
    Bottom = 2,
    Left = 4,
    TopLeft = 5,
    BottomLeft = 6,
    Right = 8,
    TopRight = 9,
    BottomRight = 10,
}

impl WaylandResizeEdge {
    #[must_use]
    pub(super) const fn wire_bits(self) -> u32 {
        self as u32
    }
}

/// Result of hit-testing a logical pointer coordinate against a Wayland CSD frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaylandCsdHit {
    None,
    Move,
    Resize(WaylandResizeEdge),
}

/// Pure CSD border & titlebar hit-test in logical surface coordinates.
///
/// Guarantees a valid `xdg_toplevel::resize_edge` (never returns invalid opposite-edge combinations
/// even on very small windows where `2 * border_px >= lw`).
#[must_use]
pub(super) fn hit_test_wayland_csd(
    lx: f32,
    ly: f32,
    lw: f32,
    lh: f32,
    resizable: bool,
    border_px: f32,
    titlebar_px: f32,
) -> WaylandCsdHit {
    if !lx.is_finite()
        || !ly.is_finite()
        || !lw.is_finite()
        || !lh.is_finite()
        || lw <= 0.0
        || lh <= 0.0
        || lx < 0.0
        || ly < 0.0
        || lx > lw
        || ly > lh
    {
        return WaylandCsdHit::None;
    }
    if resizable && border_px.is_finite() && border_px > 0.0 {
        let bx = border_px.min(lw * 0.5);
        let by = border_px.min(lh * 0.5);
        let left = lx < bx;
        let right = !left && lx >= lw - bx;
        let top = ly < by;
        let bottom = !top && ly >= lh - by;
        let edge = match (left, right, top, bottom) {
            (true, false, true, false) => Some(WaylandResizeEdge::TopLeft),
            (false, true, true, false) => Some(WaylandResizeEdge::TopRight),
            (true, false, false, true) => Some(WaylandResizeEdge::BottomLeft),
            (false, true, false, true) => Some(WaylandResizeEdge::BottomRight),
            (true, false, false, false) => Some(WaylandResizeEdge::Left),
            (false, true, false, false) => Some(WaylandResizeEdge::Right),
            (false, false, true, false) => Some(WaylandResizeEdge::Top),
            (false, false, false, true) => Some(WaylandResizeEdge::Bottom),
            _ => None,
        };
        if let Some(e) = edge {
            return WaylandCsdHit::Resize(e);
        }
    }
    if titlebar_px.is_finite() && titlebar_px > 0.0 && ly < titlebar_px.min(lh) {
        return WaylandCsdHit::Move;
    }
    WaylandCsdHit::None
}

/// Checks whether a Wayland `xdg_toplevel::configure` `states` (`wl_array` of `u32`) contains
/// `maximized` (`1`) or `fullscreen` (`2`) per `xdg-shell.xml`.
fn wl_array_has_maximized_or_fullscreen(states: Ptr) -> bool {
    const XDG_TOPLEVEL_STATE_MAXIMIZED: u32 = 1;
    const XDG_TOPLEVEL_STATE_FULLSCREEN: u32 = 2;
    if states.is_null() {
        return false;
    }
    // SAFETY: `states` is a compositor-provided `const struct wl_array*` for the duration of
    // `xdg_toplevel::configure`, whose elements are `u32` `xdg_toplevel::state` entries.
    let arr = unsafe { &*states.cast::<WlArray>() };
    if arr.data.is_null() || arr.size < std::mem::size_of::<u32>() {
        return false;
    }
    let count = arr.size / std::mem::size_of::<u32>();
    let base = arr.data.cast::<u32>();
    for i in 0..count {
        // SAFETY: `i < arr.size / 4`, so `base.add(i)` lies within `[arr.data, arr.data + arr.size)`.
        let state = unsafe { std::ptr::read_unaligned(base.add(i)) };
        if state == XDG_TOPLEVEL_STATE_MAXIMIZED || state == XDG_TOPLEVEL_STATE_FULLSCREEN {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct WaylandOutputInfo {
    global_name: u32,
    proxy_id: usize,
    phys_size: Option<(u32, u32)>,
    scale: Option<i32>,
    refresh_hz: Option<f64>,
}

/// Tracks per-`wl_output` metrics and `wl_surface.enter`/`leave` membership so mixed-DPI and
/// mixed-refresh multi-monitor setups plus hotplug/unplug resolve deterministically.
#[derive(Debug, Clone)]
struct WaylandOutputTracker {
    outputs: Vec<WaylandOutputInfo>,
    active: Vec<usize>,
    has_entered_output: bool,
    effective_phys: Option<(u32, u32)>,
    effective_scale: i32,
    effective_refresh_hz: f64,
    scale_dirty: bool,
}

impl Default for WaylandOutputTracker {
    fn default() -> Self {
        Self {
            outputs: Vec::new(),
            active: Vec::new(),
            has_entered_output: false,
            effective_phys: None,
            effective_scale: 1,
            effective_refresh_hz: 60.0,
            scale_dirty: false,
        }
    }
}

impl WaylandOutputTracker {
    fn register(&mut self, global_name: u32, proxy_id: usize) {
        if proxy_id == 0 {
            return;
        }
        if let Some(existing) = self.outputs.iter_mut().find(|o| o.proxy_id == proxy_id) {
            existing.global_name = global_name;
        } else {
            self.outputs.push(WaylandOutputInfo {
                global_name,
                proxy_id,
                phys_size: None,
                scale: None,
                refresh_hz: None,
            });
        }
        self.recompute();
    }

    fn update_mode(&mut self, proxy_id: usize, phys: (u32, u32), refresh_hz: Option<f64>) {
        if proxy_id == 0 {
            return;
        }
        if let Some(entry) = self.outputs.iter_mut().find(|o| o.proxy_id == proxy_id) {
            entry.phys_size = Some(phys);
            if let Some(hz) = refresh_hz
                && hz.is_finite()
                && (20.0..=1000.0).contains(&hz)
            {
                entry.refresh_hz = Some(hz);
            }
            self.recompute();
        }
    }

    fn update_scale(&mut self, proxy_id: usize, factor: i32) {
        if proxy_id == 0 || factor <= 0 {
            return;
        }
        if let Some(entry) = self.outputs.iter_mut().find(|o| o.proxy_id == proxy_id) {
            entry.scale = Some(factor.clamp(1, 8));
            self.recompute();
        }
    }

    fn on_surface_enter(&mut self, proxy_id: usize) {
        if proxy_id == 0 {
            return;
        }
        if !self.active.contains(&proxy_id) {
            self.active.push(proxy_id);
        }
        self.recompute();
    }

    fn on_surface_leave(&mut self, proxy_id: usize) {
        if proxy_id == 0 {
            return;
        }
        let before = self.active.len();
        self.active.retain(|&id| id != proxy_id);
        if self.active.len() != before {
            self.recompute();
        }
    }

    fn remove_by_global_name(&mut self, global_name: u32) {
        let mut removed_ids = Vec::new();
        self.outputs.retain(|o| {
            if o.global_name == global_name {
                removed_ids.push(o.proxy_id);
                false
            } else {
                true
            }
        });
        if !removed_ids.is_empty() {
            self.active.retain(|id| !removed_ids.contains(id));
            self.recompute();
        }
    }

    fn recompute(&mut self) {
        let prev_scale = self.effective_scale;
        let active_infos: Vec<WaylandOutputInfo> = self
            .active
            .iter()
            .filter_map(|id| self.outputs.iter().find(|o| o.proxy_id == *id).copied())
            .collect();
        let candidates: &[WaylandOutputInfo] = if !active_infos.is_empty() {
            self.has_entered_output = true;
            &active_infos
        } else if self.outputs.is_empty() {
            &[]
        } else if self.has_entered_output {
            // Surface left its last active output (e.g. hidden or moving between monitors) while
            // outputs still exist: retain the last effective metrics instead of rescaling back to
            // the first registered output.
            return;
        } else if let Some(first) = self.outputs.first() {
            std::slice::from_ref(first)
        } else {
            &[]
        };

        if candidates.is_empty() {
            self.effective_phys = None;
            self.effective_scale = 1;
            self.effective_refresh_hz = 60.0;
        } else {
            let mut best_scale = 1i32;
            let mut best_hz: Option<f64> = None;
            let mut best_phys_owner: Option<(i32, f64, (u32, u32))> = None;
            for info in candidates {
                let s = info.scale.unwrap_or(1).max(1);
                if s > best_scale {
                    best_scale = s;
                }
                if let Some(hz) = info.refresh_hz
                    && best_hz.is_none_or(|cur| hz > cur)
                {
                    best_hz = Some(hz);
                }
                if let Some(phys) = info.phys_size {
                    let hz = info.refresh_hz.unwrap_or(60.0);
                    let replace = match best_phys_owner {
                        None => true,
                        Some((bs, bhz, _)) => s > bs || (s == bs && hz > bhz),
                    };
                    if replace {
                        best_phys_owner = Some((s, hz, phys));
                    }
                }
            }
            self.effective_scale = best_scale;
            self.effective_refresh_hz = best_hz.unwrap_or(60.0);
            self.effective_phys = best_phys_owner.map(|(_, _, p)| p);
        }

        if self.effective_scale != prev_scale {
            self.scale_dirty = true;
        }
    }

    fn effective_phys(&self) -> Option<(u32, u32)> {
        self.effective_phys
    }

    fn effective_scale(&self) -> i32 {
        self.effective_scale
    }

    fn effective_refresh_hz(&self) -> f64 {
        self.effective_refresh_hz
    }

    fn take_scale_dirty(&mut self) -> Option<i32> {
        if self.scale_dirty {
            self.scale_dirty = false;
            Some(self.effective_scale)
        } else {
            None
        }
    }
}

struct WlXdgState {
    marshal_flags: WlMarshalFlagsFn,
    surface: Ptr,
    compositor_ver: u32,
    input: *mut WlInputState,
    scale: f64,
    configured: bool,
    configure_seq: u64,
    close_pending: bool,
    pending_resize: Option<(u32, u32)>,
    bounds_logical: Option<(u32, u32)>,
    outputs: WaylandOutputTracker,
    ext_bg_caps: u32,
    layer_configured: Option<(u32, u32)>,
    decoration: WaylandDecorationState,
}

unsafe extern "C" fn xdg_wm_base_ping(data: Ptr, wm_base: Ptr, serial: u32) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &*data.cast::<WlXdgState>() };
    unsafe { (st.marshal_flags)(wm_base, 3, null(), 1, 0, serial) };
}
unsafe extern "C" fn xdg_surface_configure(data: Ptr, xdg_surf: Ptr, serial: u32) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    st.configured = true;
    st.configure_seq = st.configure_seq.wrapping_add(1);
    // Acknowledge immediately (xdg-shell allows multiple acks before the next commit) without
    // issuing a bare `wl_surface.commit()` so the compositor latches the new geometry atomically
    // with the matching buffer attach + viewport state on the next presentation.
    unsafe {
        (st.marshal_flags)(xdg_surf, 4, null(), 1, 0, serial);
    }
}
unsafe extern "C" fn xdg_toplevel_configure(data: Ptr, _: Ptr, w: i32, h: i32, states: Ptr) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    let max_or_fs = wl_array_has_maximized_or_fullscreen(states);
    if !st.input.is_null() {
        unsafe {
            (*st.input).csd_maximized_or_fullscreen = max_or_fs;
        }
    }
    if w <= 0 || h <= 0 {
        return;
    }
    let s = if !st.input.is_null() {
        unsafe {
            (*st.input).logical_size = (w as f32, h as f32);
            (*st.input).scale_state.effective()
        }
    } else {
        st.scale
    };
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    let (pw, ph) = (
        (f64::from(w) * s).round().max(1.0) as u32,
        (f64::from(h) * s).round().max(1.0) as u32,
    );
    if !st.input.is_null() {
        unsafe { (*st.input).events.push(NativeEvent::Resize(pw, ph)) };
    } else {
        st.pending_resize = Some((pw, ph));
    }
}
unsafe extern "C" fn xdg_toplevel_close(data: Ptr, _: Ptr) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    if !st.input.is_null() {
        unsafe { (*st.input).events.push(NativeEvent::CloseRequested) };
    } else {
        st.close_pending = true;
    }
}
unsafe extern "C" fn xdg_toplevel_bounds(data: Ptr, _: Ptr, w: i32, h: i32) {
    if !data.is_null() && w > 0 && h > 0 {
        unsafe { &mut *data.cast::<WlXdgState>() }.bounds_logical = Some((w as u32, h as u32));
    }
}
unsafe extern "C" fn xdg_toplevel_caps(_: Ptr, _: Ptr, _: Ptr) {}
unsafe extern "C" fn zxdg_toplevel_decoration_configure(data: Ptr, _: Ptr, mode: u32) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    let _ = st.decoration.on_compositor_configure(mode);
    if !st.input.is_null() {
        unsafe {
            (*st.input).csd_active = st.decoration.needs_csd_chrome();
        }
    }
}
unsafe extern "C" fn clap_embedded_pos(_: Ptr, _: Ptr, _: i32, _: i32) {}
unsafe extern "C" fn clap_embedded_closed(data: Ptr, _: Ptr) {
    if !data.is_null() {
        unsafe { &mut *data.cast::<WlXdgState>() }.close_pending = true;
    }
}
unsafe extern "C" fn ext_bg_caps(data: Ptr, _: Ptr, flags: u32) {
    if !data.is_null() {
        unsafe { &mut *data.cast::<WlXdgState>() }.ext_bg_caps = flags;
    }
}

struct WlOutputEntry {
    global_name: u32,
    proxy: Ptr,
    ver: u32,
    xdg_output: Ptr,
    name: Option<String>,
    refresh_hz: Option<f64>,
    xdg_state: *mut WlXdgState,
}
unsafe extern "C" fn wl_out_geom(
    _: Ptr,
    _: Ptr,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: *const c_char,
    _: *const c_char,
    _: i32,
) {
}
unsafe extern "C" fn wl_out_mode(data: Ptr, _: Ptr, flags: u32, w: i32, h: i32, refresh_mhz: i32) {
    if !data.is_null() && (flags & 1) != 0 && w > 0 && h > 0 {
        let entry = unsafe { &mut *data.cast::<WlOutputEntry>() };
        let valid_hz = if refresh_mhz > 0 {
            let hz = f64::from(refresh_mhz) / 1000.0;
            (hz.is_finite() && (20.0..=1000.0).contains(&hz)).then_some(hz)
        } else {
            None
        };
        if let Some(hz) = valid_hz {
            entry.refresh_hz = Some(hz);
        }
        if !entry.xdg_state.is_null() {
            unsafe { &mut *entry.xdg_state }.outputs.update_mode(
                entry.proxy as usize,
                (w as u32, h as u32),
                valid_hz,
            );
        }
    }
}
unsafe extern "C" fn wl_out_done(_: Ptr, _: Ptr) {}
unsafe extern "C" fn wl_out_scale(data: Ptr, _: Ptr, factor: i32) {
    if !data.is_null() && factor > 0 {
        let entry = unsafe { &*data.cast::<WlOutputEntry>() };
        if !entry.xdg_state.is_null() {
            unsafe { &mut *entry.xdg_state }
                .outputs
                .update_scale(entry.proxy as usize, factor);
        }
    }
}
unsafe extern "C" fn wl_surface_enter(data: Ptr, _: Ptr, output: Ptr) {
    if !data.is_null() && !output.is_null() {
        unsafe { &mut *data.cast::<WlXdgState>() }
            .outputs
            .on_surface_enter(output as usize);
    }
}
unsafe extern "C" fn wl_surface_leave(data: Ptr, _: Ptr, output: Ptr) {
    if !data.is_null() && !output.is_null() {
        unsafe { &mut *data.cast::<WlXdgState>() }
            .outputs
            .on_surface_leave(output as usize);
    }
}
unsafe extern "C" fn wl_out_name(data: Ptr, _: Ptr, name: *const c_char) {
    if !data.is_null()
        && !name.is_null()
        && let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str()
    {
        unsafe { &mut *data.cast::<WlOutputEntry>() }.name = Some(s.to_owned());
    }
}
unsafe extern "C" fn wl_out_desc(_: Ptr, _: Ptr, _: *const c_char) {}
unsafe extern "C" fn zxdg_out_pos(_: Ptr, _: Ptr, _: i32, _: i32) {}
unsafe extern "C" fn zxdg_out_size(_: Ptr, _: Ptr, _: i32, _: i32) {}
unsafe extern "C" fn zxdg_out_done(_: Ptr, _: Ptr) {}
unsafe extern "C" fn zxdg_out_name(data: Ptr, _: Ptr, name: *const c_char) {
    if !data.is_null()
        && !name.is_null()
        && let Ok(s) = unsafe { CStr::from_ptr(name) }.to_str()
    {
        let entry = unsafe { &mut *data.cast::<WlOutputEntry>() };
        if entry.name.is_none() {
            entry.name = Some(s.to_owned());
        }
    }
}
unsafe extern "C" fn zxdg_out_desc(_: Ptr, _: Ptr, _: *const c_char) {}

unsafe extern "C" fn zwlr_layer_surface_configure(
    data: Ptr,
    layer_surf: Ptr,
    serial: u32,
    w: u32,
    h: u32,
) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    st.configured = true;
    unsafe { (st.marshal_flags)(layer_surf, 6, null(), 1, 0, serial) };
    if w > 0 && h > 0 {
        st.layer_configured = Some((w, h));
        let s = if !st.input.is_null() {
            unsafe { (*st.input).scale_state.effective() }
        } else {
            st.scale
        };
        let (pw, ph) = layer_physical_size((w, h), s);
        if !st.input.is_null() {
            unsafe { (*st.input).events.push(NativeEvent::Resize(pw, ph)) };
        } else {
            st.pending_resize = Some((pw, ph));
        }
    }
}
unsafe extern "C" fn zwlr_layer_surface_closed(data: Ptr, _: Ptr) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlXdgState>() };
    if !st.input.is_null() {
        unsafe { (*st.input).events.push(NativeEvent::CloseRequested) };
    } else {
        st.close_pending = true;
    }
}
struct WlActDone {
    marshal_flags: WlMarshalFlagsFn,
    activation: Ptr,
    target_surface: Ptr,
}
unsafe extern "C" fn xdg_act_token_done(data: Ptr, tok_obj: Ptr, token: *const c_char) {
    if data.is_null() {
        return;
    }
    let st = unsafe { Box::from_raw(data.cast::<WlActDone>()) };
    if !token.is_null() && !st.activation.is_null() && !st.target_surface.is_null() {
        unsafe { (st.marshal_flags)(st.activation, 2, null(), 1, 0, token, st.target_surface) };
    }
    unsafe { (st.marshal_flags)(tok_obj, 4, null(), 1, WL_MARSHAL_FLAG_DESTROY) };
}

static XDG_WM_BASE_LISTENER: XdgWmBaseListener = XdgWmBaseListener {
    ping: xdg_wm_base_ping,
};
static XDG_SURFACE_LISTENER: XdgSurfaceListener = XdgSurfaceListener {
    configure: xdg_surface_configure,
};
static XDG_TOPLEVEL_LISTENER: XdgToplevelListener = XdgToplevelListener {
    configure: xdg_toplevel_configure,
    close: xdg_toplevel_close,
    configure_bounds: xdg_toplevel_bounds,
    wm_capabilities: xdg_toplevel_caps,
};
static ZXDG_TOPLEVEL_DECORATION_LISTENER: ZxdgToplevelDecorationListener =
    ZxdgToplevelDecorationListener {
        configure: zxdg_toplevel_decoration_configure,
    };
static CLAP_EMBEDDED_LISTENER: ClapEmbeddedListener = ClapEmbeddedListener {
    position: clap_embedded_pos,
    closed: clap_embedded_closed,
};
static EXT_BG_MGR_LISTENER: ExtBgMgrListener = ExtBgMgrListener {
    capabilities: ext_bg_caps,
};
static WL_OUTPUT_LISTENER: WlOutputListener = WlOutputListener {
    geometry: wl_out_geom,
    mode: wl_out_mode,
    done: wl_out_done,
    scale: wl_out_scale,
    name: wl_out_name,
    description: wl_out_desc,
};
static ZXDG_OUTPUT_LISTENER: ZxdgOutputListener = ZxdgOutputListener {
    logical_position: zxdg_out_pos,
    logical_size: zxdg_out_size,
    done: zxdg_out_done,
    name: zxdg_out_name,
    description: zxdg_out_desc,
};
static ZWLR_LAYER_SURFACE_LISTENER: ZwlrLayerSurfaceListener = ZwlrLayerSurfaceListener {
    configure: zwlr_layer_surface_configure,
    closed: zwlr_layer_surface_closed,
};
static XDG_ACT_TOKEN_LISTENER: XdgActTokenListener = XdgActTokenListener {
    done: xdg_act_token_done,
};
static WL_SURFACE_LISTENER: WlSurfaceListener = WlSurfaceListener {
    enter: wl_surface_enter,
    leave: wl_surface_leave,
};
static WP_FRAC_SCALE_LISTENER: WpFracScaleListener = WpFracScaleListener {
    preferred_scale: wp_frac_preferred_scale,
};

struct WlRegState {
    marshal_flags: WlMarshalFlagsFn,
    proxy_destroy: unsafe extern "C" fn(Ptr),
    proxy_add_listener: unsafe extern "C" fn(Ptr, *const *const c_void, Ptr) -> c_int,
    proxy_set_queue: Option<unsafe extern "C" fn(Ptr, Ptr)>,
    queue: Ptr,
    xdg_state: *mut WlXdgState,
    want_subcompositor: bool,
    want_nested: bool,
    discovery_done: bool,
    added_outputs: Vec<*mut WlOutputEntry>,
    removed_names: Vec<u32>,
    compositor_iface: *const c_void,
    shm_iface: *const c_void,
    subcompositor_iface: *const c_void,
    seat_iface: *const c_void,
    output_iface: *const c_void,
    compositor: Ptr,
    compositor_ver: u32,
    shm: Ptr,
    subcompositor: Ptr,
    seat: Ptr,
    seat_ver: u32,
    outputs: Vec<(u32, Ptr, u32)>,
    cursor_manager: Ptr,
    data_manager: Ptr,
    data_version: u32,
    xdg_version: u32,
    xdg_wm_base: Ptr,
    xdg_decoration_mgr: Ptr,
    clap_embed: Ptr,
    zxdg_importer: Ptr,
    xdg_activation: Ptr,
    ext_bg_mgr: Ptr,
    kde_blur_mgr: Ptr,
    viewporter: Ptr,
    frac_mgr: Ptr,
    layer_shell: Ptr,
    layer_shell_ver: u32,
    xdg_output_mgr: Ptr,
    xdg_output_mgr_ver: u32,
    text_input_mgr: Ptr,
}

unsafe extern "C" fn wl_registry_global(
    data: Ptr,
    registry: Ptr,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    if data.is_null() || interface.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlRegState>() };
    let iface_bytes = unsafe { CStr::from_ptr(interface) }.to_bytes();
    if st.discovery_done {
        if iface_bytes == b"wl_output" && !st.output_iface.is_null() {
            let ver = version.clamp(1, 4);
            let iface_name = unsafe { *st.output_iface.cast::<*const c_char>() };
            let out_p = unsafe {
                (st.marshal_flags)(
                    registry,
                    0,
                    st.output_iface,
                    ver,
                    0,
                    name,
                    iface_name,
                    ver,
                    null::<c_void>(),
                )
            };
            if !out_p.is_null() {
                if !st.queue.is_null()
                    && let Some(psq) = st.proxy_set_queue
                {
                    unsafe { psq(out_p, st.queue) };
                }
                let xdg_out = if !st.xdg_output_mgr.is_null() && st.xdg_output_mgr_ver >= 2 {
                    let xo = unsafe {
                        (st.marshal_flags)(
                            st.xdg_output_mgr,
                            1,
                            protocol_interface::<ZxdgOutputV1>(),
                            st.xdg_output_mgr_ver,
                            0,
                            null::<c_void>(),
                            out_p,
                        )
                    };
                    if !xo.is_null()
                        && !st.queue.is_null()
                        && let Some(psq) = st.proxy_set_queue
                    {
                        unsafe { psq(xo, st.queue) };
                    }
                    xo
                } else {
                    null_mut()
                };
                let entry = Box::into_raw(Box::new(WlOutputEntry {
                    global_name: name,
                    proxy: out_p,
                    ver,
                    xdg_output: xdg_out,
                    name: None,
                    refresh_hz: None,
                    xdg_state: st.xdg_state,
                }));
                if !st.xdg_state.is_null() {
                    unsafe { (*st.xdg_state).outputs.register(name, out_p as usize) };
                }
                // Attach listeners immediately on bind so initial geometry/mode/scale events
                // dispatched before `sweep_removed_globals` are never dropped.
                unsafe {
                    (st.proxy_add_listener)(
                        out_p,
                        (&WL_OUTPUT_LISTENER as *const WlOutputListener).cast(),
                        entry.cast(),
                    );
                    if !xdg_out.is_null() {
                        (st.proxy_add_listener)(
                            xdg_out,
                            (&ZXDG_OUTPUT_LISTENER as *const ZxdgOutputListener).cast(),
                            entry.cast(),
                        );
                    }
                }
                st.added_outputs.push(entry);
            }
        }
        return;
    }
    let bind_custom = |iface: *const c_void, cname: &CStr, ver: u32| -> Ptr {
        unsafe {
            (st.marshal_flags)(
                registry,
                0,
                iface,
                ver,
                0,
                name,
                cname.as_ptr(),
                ver,
                null::<c_void>(),
            )
        }
    };
    if iface_bytes == b"wl_compositor" && st.compositor.is_null() {
        let ver = version.clamp(1, 4);
        let iface_name = unsafe { *st.compositor_iface.cast::<*const c_char>() };
        st.compositor = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.compositor_iface,
                ver,
                0,
                name,
                iface_name,
                ver,
                null::<c_void>(),
            )
        };
        st.compositor_ver = ver;
    } else if iface_bytes == b"wl_shm" && st.shm.is_null() {
        let iface_name = unsafe { *st.shm_iface.cast::<*const c_char>() };
        st.shm = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.shm_iface,
                1,
                0,
                name,
                iface_name,
                1u32,
                null::<c_void>(),
            )
        };
    } else if st.want_subcompositor
        && iface_bytes == b"wl_subcompositor"
        && st.subcompositor.is_null()
    {
        let iface_name = unsafe { *st.subcompositor_iface.cast::<*const c_char>() };
        st.subcompositor = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.subcompositor_iface,
                1,
                0,
                name,
                iface_name,
                1u32,
                null::<c_void>(),
            )
        };
    } else if iface_bytes == b"wl_seat" && st.seat.is_null() {
        let ver = version.clamp(1, 8);
        let iface_name = unsafe { *st.seat_iface.cast::<*const c_char>() };
        st.seat = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.seat_iface,
                ver,
                0,
                name,
                iface_name,
                ver,
                null::<c_void>(),
            )
        };
        st.seat_ver = ver;
    } else if iface_bytes == b"wl_output" && !st.output_iface.is_null() {
        let ver = version.clamp(1, 4);
        let iface_name = unsafe { *st.output_iface.cast::<*const c_char>() };
        let out_p = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.output_iface,
                ver,
                0,
                name,
                iface_name,
                ver,
                null::<c_void>(),
            )
        };
        if !out_p.is_null() {
            st.outputs.push((name, out_p, ver));
        }
    } else if iface_bytes == b"wp_cursor_shape_manager_v1" && st.cursor_manager.is_null() {
        st.cursor_manager = bind_custom(
            protocol_interface::<WpCursorShapeManagerV1>(),
            c"wp_cursor_shape_manager_v1",
            1,
        );
    } else if iface_bytes == b"wl_data_device_manager" && st.data_manager.is_null() {
        st.data_version = version.clamp(1, 3);
        st.data_manager = bind_custom(
            protocol_interface::<WlDataDeviceManager>(),
            c"wl_data_device_manager",
            st.data_version,
        );
    } else if iface_bytes == b"xdg_wm_base" && st.xdg_wm_base.is_null() {
        st.xdg_version = version.clamp(1, 4);
        st.xdg_wm_base = bind_custom(
            protocol_interface::<wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase>(),
            c"xdg_wm_base",
            st.xdg_version,
        );
    } else if iface_bytes == b"zxdg_decoration_manager_v1" && st.xdg_decoration_mgr.is_null() {
        st.xdg_decoration_mgr = bind_custom(
            protocol_interface::<ZxdgDecorationManagerV1>(),
            c"zxdg_decoration_manager_v1",
            1,
        );
    } else if st.want_nested
        && iface_bytes == b"clap_surface_embedding_v1"
        && st.clap_embed.is_null()
    {
        st.clap_embed = bind_custom(
            std::ptr::from_ref(&CLAP_EMBED_IFACE).cast(),
            c"clap_surface_embedding_v1",
            1,
        );
    } else if iface_bytes == b"zxdg_importer_v2" && st.zxdg_importer.is_null() {
        st.zxdg_importer = bind_custom(
            protocol_interface::<
                wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2,
            >(),
            c"zxdg_importer_v2",
            1,
        );
    } else if iface_bytes == b"xdg_activation_v1" && st.xdg_activation.is_null() {
        st.xdg_activation = bind_custom(
            protocol_interface::<
                wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1,
            >(),
            c"xdg_activation_v1",
            1,
        );
    } else if iface_bytes == b"ext_background_effect_manager_v1" && st.ext_bg_mgr.is_null() {
        let mgr = bind_custom(protocol_interface::<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1>(), c"ext_background_effect_manager_v1", 1);
        if !mgr.is_null() {
            if !st.queue.is_null()
                && let Some(psq) = st.proxy_set_queue
            {
                unsafe { psq(mgr, st.queue) };
            }
            if !st.xdg_state.is_null() {
                unsafe {
                    (st.proxy_add_listener)(
                        mgr,
                        (&EXT_BG_MGR_LISTENER as *const ExtBgMgrListener).cast(),
                        st.xdg_state.cast(),
                    )
                };
            }
        }
        st.ext_bg_mgr = mgr;
    } else if iface_bytes == b"org_kde_kwin_blur_manager" && st.kde_blur_mgr.is_null() {
        st.kde_blur_mgr = bind_custom(
            std::ptr::from_ref(&KDE_BLUR_MGR_IFACE).cast(),
            c"org_kde_kwin_blur_manager",
            1,
        );
    } else if iface_bytes == b"wp_viewporter" && st.viewporter.is_null() {
        st.viewporter = bind_custom(protocol_interface::<WpViewporter>(), c"wp_viewporter", 1);
    } else if iface_bytes == b"wp_fractional_scale_manager_v1" && st.frac_mgr.is_null() {
        st.frac_mgr = bind_custom(
            protocol_interface::<WpFractionalScaleManagerV1>(),
            c"wp_fractional_scale_manager_v1",
            1,
        );
    } else if iface_bytes == b"zwlr_layer_shell_v1" && st.layer_shell.is_null() {
        st.layer_shell_ver = version.clamp(1, 4);
        st.layer_shell = bind_custom(
            protocol_interface::<ZwlrLayerShellV1>(),
            c"zwlr_layer_shell_v1",
            st.layer_shell_ver,
        );
    } else if iface_bytes == b"zxdg_output_manager_v1" && st.xdg_output_mgr.is_null() {
        st.xdg_output_mgr_ver = version.clamp(1, 3);
        st.xdg_output_mgr = bind_custom(
            protocol_interface::<ZxdgOutputManagerV1>(),
            c"zxdg_output_manager_v1",
            st.xdg_output_mgr_ver,
        );
    } else if iface_bytes == b"zwp_text_input_manager_v3" && st.text_input_mgr.is_null() {
        st.text_input_mgr = bind_custom(
            protocol_interface::<ZwpTextInputManagerV3>(),
            c"zwp_text_input_manager_v3",
            1,
        );
    }
}

unsafe extern "C" fn wl_registry_global_remove(data: Ptr, _: Ptr, name: u32) {
    if data.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlRegState>() };
    if !st.discovery_done {
        let mut idx = 0;
        while idx < st.outputs.len() {
            if st.outputs[idx].0 == name {
                let (_, op, ov) = st.outputs.swap_remove(idx);
                unsafe {
                    if ov >= 3 {
                        (st.marshal_flags)(op, 0, null(), ov, WL_MARSHAL_FLAG_DESTROY);
                    } else {
                        (st.proxy_destroy)(op);
                    }
                }
            } else {
                idx += 1;
            }
        }
    } else {
        let mut idx = 0;
        let mut handled_pending = false;
        while idx < st.added_outputs.len() {
            let entry_ptr = st.added_outputs[idx];
            if unsafe { (*entry_ptr).global_name } == name {
                st.added_outputs.swap_remove(idx);
                if !st.xdg_state.is_null() {
                    unsafe { (*st.xdg_state).outputs.remove_by_global_name(name) };
                }
                unsafe {
                    let entry = Box::from_raw(entry_ptr);
                    if !entry.xdg_output.is_null() {
                        (st.marshal_flags)(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                    }
                    if !entry.proxy.is_null() {
                        if entry.ver >= 3 {
                            (st.marshal_flags)(
                                entry.proxy,
                                0,
                                null(),
                                entry.ver,
                                WL_MARSHAL_FLAG_DESTROY,
                            );
                        } else {
                            (st.proxy_destroy)(entry.proxy);
                        }
                    }
                }
                handled_pending = true;
            } else {
                idx += 1;
            }
        }
        if !handled_pending {
            st.removed_names.push(name);
        }
    }
}
static WL_REGISTRY_LISTENER: WlRegistryListener = WlRegistryListener {
    global: wl_registry_global,
    global_remove: wl_registry_global_remove,
};

pub(super) fn create_shm_fd(size: usize) -> Result<c_int, WindowError> {
    #[cfg(target_arch = "x86_64")]
    const SYS_MEMFD_CREATE: c_long = 319;
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    const SYS_MEMFD_CREATE: c_long = 279;
    #[cfg(target_arch = "x86")]
    const SYS_MEMFD_CREATE: c_long = 356;
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "x86"
    )))]
    const SYS_MEMFD_CREATE: c_long = -1;
    let mut fd: c_int = if SYS_MEMFD_CREATE >= 0 {
        unsafe { syscall(SYS_MEMFD_CREATE, c"morf-wl-shm".as_ptr(), 1u32) as c_int }
    } else {
        -1
    };
    if fd < 0 {
        static SHM_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SHM_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = unsafe { getpid() };
        let path = format!("/dev/shm/morf_wl_{pid}_{seq}\0");
        fd = unsafe { open(path.as_ptr().cast(), 0x800C2, 0o600u32) };
        if fd >= 0 {
            unsafe { unlink(path.as_ptr().cast()) };
        }
    }
    if fd < 0 {
        return Err(WindowError::WindowCreateFailed);
    }
    let len = c_long::try_from(size).map_err(|_| {
        unsafe { close(fd) };
        WindowError::InvalidDimensions
    })?;
    if unsafe { ftruncate(fd, len) } != 0 {
        unsafe { close(fd) };
        return Err(WindowError::WindowCreateFailed);
    }
    Ok(fd)
}

/// Maximum lazily allocated CPU `wl_shm` buffer slots (double-buffered normally,
/// expanding on demand to triple-buffered under compositor backpressure).
const MAX_SHM_SLOTS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShmSlotDecision {
    Use(usize),
    DispatchThenRetry,
    SkipBackpressure,
}

/// Picks an idle `wl_shm` slot before dispatching pending compositor release events.
///
/// Prefers already-allocated idle slots, then allocates up to 2 slots (double buffering)
/// on demand; when both are busy, asks the caller to dispatch pending `wl_buffer::release`
/// events before expanding to a 3rd slot or skipping under backpressure.
fn select_shm_slot_initial(
    slots: &[(bool, bool); MAX_SHM_SLOTS],
    next_slot: usize,
) -> ShmSlotDecision {
    let start = next_slot % MAX_SHM_SLOTS;
    for offset in 0..MAX_SHM_SLOTS {
        let idx = (start + offset) % MAX_SHM_SLOTS;
        let (allocated, busy) = slots[idx];
        if allocated && !busy {
            return ShmSlotDecision::Use(idx);
        }
    }
    let allocated_count = slots.iter().filter(|&&(allocated, _)| allocated).count();
    if allocated_count < 2
        && let Some(idx) = slots.iter().position(|&(allocated, _)| !allocated)
    {
        return ShmSlotDecision::Use(idx);
    }
    ShmSlotDecision::DispatchThenRetry
}

/// Picks an idle `wl_shm` slot after dispatching pending `wl_buffer::release` events:
/// reuses any newly released slot, else allocates the 3rd triple-buffer slot on demand,
/// else skips presenting gracefully under compositor backpressure.
fn select_shm_slot_after_dispatch(
    slots: &[(bool, bool); MAX_SHM_SLOTS],
    next_slot: usize,
) -> ShmSlotDecision {
    let start = next_slot % MAX_SHM_SLOTS;
    for offset in 0..MAX_SHM_SLOTS {
        let idx = (start + offset) % MAX_SHM_SLOTS;
        let (allocated, busy) = slots[idx];
        if allocated && !busy {
            return ShmSlotDecision::Use(idx);
        }
    }
    if let Some(idx) = slots.iter().position(|&(allocated, _)| !allocated) {
        return ShmSlotDecision::Use(idx);
    }
    ShmSlotDecision::SkipBackpressure
}

struct ShmSlot {
    pool: Ptr,
    buffer: Ptr,
    fd: c_int,
    ptr: Ptr,
    size: usize,
    w: u32,
    h: u32,
    release: *mut ShmSlotRelease,
}
impl ShmSlot {
    fn empty() -> Self {
        Self {
            pool: null_mut(),
            buffer: null_mut(),
            fd: -1,
            ptr: null_mut(),
            size: 0,
            w: 0,
            h: 0,
            release: null_mut(),
        }
    }
    #[inline]
    fn is_allocated(&self) -> bool {
        !self.buffer.is_null() && !self.ptr.is_null()
    }
    #[inline]
    fn is_busy(&self) -> bool {
        !self.release.is_null() && unsafe { (*self.release).busy.load(Ordering::Acquire) }
    }
    #[inline]
    fn set_busy(&self, v: bool) {
        if !self.release.is_null() {
            unsafe { (*self.release).busy.store(v, Ordering::Release) };
        }
    }
    fn destroy(&mut self, marshal_flags: WlMarshalFlagsFn) {
        unsafe {
            if !self.buffer.is_null() {
                marshal_flags(self.buffer, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.buffer = null_mut();
            }
            if !self.pool.is_null() {
                marshal_flags(self.pool, 1, null(), 1, WL_MARSHAL_FLAG_DESTROY);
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
            self.w = 0;
            self.h = 0;
            self.set_busy(false);
        }
    }
}

/// Maximum wait for a bounded initial Wayland `wl_display::sync` handshake so a stalled
/// compositor cannot deadlock the DAW UI thread.
const WAYLAND_INIT_SYNC_TIMEOUT_MS: u64 = 250;

struct WlSyncDone {
    done: AtomicBool,
    proxy_destroy: unsafe extern "C" fn(Ptr),
}

unsafe extern "C" fn wl_sync_done(data: Ptr, cb: Ptr, _: u32) {
    if !data.is_null() {
        let st = unsafe { &*data.cast::<WlSyncDone>() };
        st.done.store(true, Ordering::Release);
        if !cb.is_null() {
            unsafe { (st.proxy_destroy)(cb) };
        }
    }
}

static WL_SYNC_CALLBACK_LISTENER: WlCallbackListener = WlCallbackListener { done: wl_sync_done };

/// Non-blocking / bounded `wl_display::sync` replacement for unbounded `wl_display_roundtrip`.
///
/// Sends `wl_display::sync` on `queue` (or default queue if null), flushes, and polls the
/// Wayland socket with a strict deadline (`timeout_ms`) so a stalled compositor fails cleanly
/// instead of freezing the DAW UI thread indefinitely.
unsafe fn bounded_wayland_sync(dpy: Ptr, queue: Ptr, fns: &WaylandFns, timeout_ms: u64) -> bool {
    if dpy.is_null() || fns.callback_iface.is_null() {
        return false;
    }
    let dpy_target = if !queue.is_null()
        && let (Some(cw), Some(psq)) = (fns.proxy_create_wrapper, fns.proxy_set_queue)
    {
        let w = unsafe { cw(dpy) };
        if !w.is_null() {
            unsafe { psq(w, queue) };
            w
        } else {
            dpy
        }
    } else {
        dpy
    };
    let cb = unsafe {
        (fns.marshal_flags)(
            dpy_target,
            0, // wl_display::sync
            fns.callback_iface,
            1,
            0,
            null::<c_void>(),
        )
    };
    if dpy_target != dpy
        && let Some(wd) = fns.proxy_wrapper_destroy
    {
        unsafe { wd(dpy_target) };
    }
    if cb.is_null() {
        return false;
    }
    if !queue.is_null()
        && let Some(psq) = fns.proxy_set_queue
    {
        unsafe { psq(cb, queue) };
    }
    let sync_state = WlSyncDone {
        done: AtomicBool::new(false),
        proxy_destroy: fns.proxy_destroy,
    };
    unsafe {
        (fns.proxy_add_listener)(
            cb,
            (&WL_SYNC_CALLBACK_LISTENER as *const WlCallbackListener).cast(),
            (&raw const sync_state).cast_mut().cast(),
        );
    }
    let disp = |d: Ptr, q: Ptr| -> c_int {
        if !q.is_null()
            && let Some(dq) = fns.dispatch_queue_pending
        {
            unsafe { dq(d, q) }
        } else {
            unsafe { (fns.dispatch_pending)(d) }
        }
    };
    let prep = |d: Ptr, q: Ptr| -> c_int {
        if !q.is_null()
            && let Some(pq) = fns.prepare_read_queue
        {
            unsafe { pq(d, q) }
        } else {
            unsafe { (fns.prepare_read)(d) }
        }
    };
    let fd = unsafe { (fns.get_fd)(dpy) };
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let _ = unsafe { (fns.flush)(dpy) };
    while !sync_state.done.load(Ordering::Acquire) {
        if disp(dpy, queue) < 0 {
            break;
        }
        if sync_state.done.load(Ordering::Acquire) {
            break;
        }
        if prep(dpy, queue) != 0 {
            continue;
        }
        let _ = unsafe { (fns.flush)(dpy) };
        let now = Instant::now();
        if now >= deadline {
            unsafe { (fns.cancel_read)(dpy) };
            break;
        }
        let rem_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, i32::MAX as u128) as c_int;
        let mut pfd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        let n = unsafe { poll(&raw mut pfd, 1, rem_ms) };
        if n <= 0 || (pfd.revents & (POLLHUP | POLLERR)) != 0 {
            unsafe { (fns.cancel_read)(dpy) };
            if n < 0 || (pfd.revents & (POLLHUP | POLLERR)) != 0 {
                break;
            }
            continue;
        }
        if (pfd.revents & POLLIN) != 0 {
            if unsafe { (fns.read_events)(dpy) } != 0 {
                break;
            }
            if disp(dpy, queue) < 0 {
                break;
            }
        } else {
            unsafe { (fns.cancel_read)(dpy) };
        }
    }
    let finished = sync_state.done.load(Ordering::Acquire);
    if !finished {
        // Destroy the timed-out wl_callback before `sync_state` goes out of scope so
        // libwayland cannot later invoke `wl_sync_done` with a dangling stack pointer.
        unsafe { (fns.proxy_destroy)(cb) };
    }
    finished
}

/// Native Wayland window handle.
///
/// Field declaration order mirrors the required child-before-parent teardown sequence (also
/// enforced explicitly in [`Self::destroy`]):
/// 1. SHM slots and child role/extension proxies (`layer_surface`, `xdg_toplevel`, `xdg_surface`,
///    `clap_embedded`, `viewport`, `frac_scale`, `ext_bg_surf`, `kde_blur`, `zxdg_imported`).
/// 2. Surface hierarchy (`subsurface`, `surface`) — destroyed before freeing listener user_data.
/// 3. Boxed listener state (`frame_cb`, `xdg_state`, `input`, `reg_state`) and `fallback_epoll`.
/// 4. Bound globals (`seat`, `outputs`, shell/extension managers, `subcompositor`, `shm`, `compositor`, `registry`).
/// 5. Event queue (`queue`), Wayland display (`dpy`), and `libwayland-client` handle (`lib`).
pub(super) struct WaylandWindow {
    slots: [ShmSlot; MAX_SHM_SLOTS],
    next_slot: usize,
    last_presented_slot: Option<usize>,
    last_cpu_present_deferred: bool,
    shm_backpressure_waiting: Arc<AtomicBool>,
    shm_redraw_ready: Arc<AtomicBool>,
    layer_surface: Ptr,
    xdg_decoration: Ptr,
    xdg_toplevel: Ptr,
    xdg_surface: Ptr,
    clap_embedded: Ptr,
    zxdg_imported: Ptr,
    ext_bg_surf: Ptr,
    kde_blur: Ptr,
    viewport: Ptr,
    frac_scale: Ptr,
    subsurface: Ptr,
    pub(super) surface: Ptr,
    frame_cb: *mut WlFrameCallbackState,
    xdg_state: *mut WlXdgState,
    pub(super) input: *mut WlInputState,
    reg_state: *mut WlRegState,
    fallback_epoll: Option<OwnedFd>,
    text_input_mgr: Ptr,
    cursor_manager: Ptr,
    pub(super) data_manager: Ptr,
    seat: Ptr,
    outputs: Vec<*mut WlOutputEntry>,
    xdg_output_mgr: Ptr,
    layer_shell: Ptr,
    layer_shell_ver: u32,
    xdg_decoration_mgr: Ptr,
    xdg_wm_base: Ptr,
    clap_embed: Ptr,
    zxdg_importer: Ptr,
    xdg_activation: Ptr,
    ext_bg_mgr: Ptr,
    kde_blur_mgr: Ptr,
    viewporter: Ptr,
    frac_mgr: Ptr,
    subcompositor: Ptr,
    pub(super) shm: Ptr,
    pub(super) compositor: Ptr,
    pub(super) compositor_ver: u32,
    registry: Ptr,
    queue: Ptr,
    dpy: Ptr,
    lib: Ptr,
    owns_display: bool,
    is_nested: bool,
    readiness: WaylandSurfaceReadiness,
    dock_options: Option<crate::shell::DockOptions>,
    dock_reserved: bool,
    granted_backdrop: crate::Backdrop,
    backdrop_region: Option<(i32, i32)>,
    pending_surface_geometry: bool,
    pending_backdrop: bool,
    buf_w: u32,
    buf_h: u32,
    host_backdrop_size: Option<(u32, u32)>,
    host_backdrop_seq: u64,
    resizable: bool,
    pub(super) scale: f64,
    pub(super) wake: Arc<WakeFd>,
    bgra: Vec<u8>,
    last_transient: Option<String>,
    last_activation_token: Option<String>,
    disconnected: bool,
    close_pending: bool,
    wants_write: bool,
    destroyed: bool,
    pub(super) fns: WaylandFns,
}

impl std::fmt::Debug for WaylandWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandWindow")
            .field("surface", &self.surface)
            .field("subsurface", &self.subsurface)
            .field("scale", &self.scale)
            .finish()
    }
}

impl WaylandWindow {
    pub(super) fn open_with_options(
        parent_dpy: Option<usize>,
        parent_surf: usize,
        w: u32,
        h: u32,
        title: &str,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        Self::open_inner(parent_dpy, parent_surf, None, w, h, title, options)
    }
    pub(super) fn set_key_claims(&mut self, claims: &crate::KeyClaims) {
        let hosted = self.is_nested || !self.subsurface.is_null() || !self.clap_embedded.is_null();
        if !self.input.is_null() {
            unsafe { (*self.input).keys.set(claims, hosted) };
        }
    }
    pub(super) fn open_nested(
        socket: Option<OwnedFd>,
        token: &str,
        w: u32,
        h: u32,
        title: &str,
    ) -> Result<Self, WindowError> {
        let Some(socket) = socket else {
            return Err(WindowError::WindowCreateFailed);
        };
        Self::open_inner(
            None,
            0,
            Some((socket, token)),
            w,
            h,
            title,
            &super::WindowOpenOptions::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        parent_dpy: Option<usize>,
        parent_surf: usize,
        nested: Option<(OwnedFd, &str)>,
        mut w: u32,
        mut h: u32,
        title: &str,
        options: &super::WindowOpenOptions,
    ) -> Result<Self, WindowError> {
        let (nested_fd, nested_token) = match nested {
            Some((fd, tok)) => (Some(fd), Some(tok)),
            None => (None, None),
        };
        if nested_token.is_none()
            && ((parent_dpy.is_none() && parent_surf != 0) || matches!(parent_dpy, Some(0)))
        {
            return Err(WindowError::WindowCreateFailed);
        }
        let lib = unsafe { dlopen(c"libwayland-client.so.0".as_ptr(), 1) };
        if lib.is_null() {
            return Err(WindowError::LibraryUnavailable("libwayland-client.so.0"));
        }
        let fns = match unsafe { WaylandFns::load(lib) } {
            Ok(fns) => fns,
            Err(err) => {
                unsafe { dlclose(lib) };
                return Err(err);
            }
        };

        let (dpy, owns_display) = if let Some(fd) = nested_fd {
            let Some(cf) = fns.connect_fd else {
                unsafe { dlclose(lib) };
                return Err(WindowError::LibraryUnavailable("wl_display_connect_to_fd"));
            };
            // Ownership transfers unconditionally to `wl_display_connect_to_fd`:
            // libwayland closes `fd` on both failure and later `wl_display_disconnect`.
            let d = unsafe { cf(fd.into_raw_fd()) };
            if d.is_null() {
                unsafe { dlclose(lib) };
                return Err(WindowError::DisplayOpenFailed);
            }
            (d, true)
        } else {
            match parent_dpy {
                Some(raw) => (raw as Ptr, false),
                None => {
                    let d = unsafe { (fns.connect)(null()) };
                    if d.is_null() {
                        unsafe { dlclose(lib) };
                        return Err(WindowError::DisplayOpenFailed);
                    }
                    (d, true)
                }
            }
        };
        let queue = if !owns_display {
            fns.create_queue.map_or(null_mut(), |cq| unsafe { cq(dpy) })
        } else {
            null_mut()
        };
        let (marshal_flags, proxy_destroy, proxy_add_listener, proxy_set_queue) = (
            fns.marshal_flags,
            fns.proxy_destroy,
            fns.proxy_add_listener,
            fns.proxy_set_queue,
        );
        let mut win = Self {
            lib,
            dpy,
            queue,
            registry: null_mut(),
            reg_state: null_mut(),
            owns_display,
            is_nested: nested_token.is_some(),
            readiness: WaylandSurfaceReadiness::Ready,
            compositor: null_mut(),
            compositor_ver: 1,
            shm: null_mut(),
            subcompositor: null_mut(),
            seat: null_mut(),
            outputs: Vec::new(),
            xdg_output_mgr: null_mut(),
            cursor_manager: null_mut(),
            data_manager: null_mut(),
            text_input_mgr: null_mut(),
            surface: null_mut(),
            subsurface: null_mut(),
            xdg_decoration_mgr: null_mut(),
            xdg_wm_base: null_mut(),
            xdg_surface: null_mut(),
            xdg_toplevel: null_mut(),
            xdg_decoration: null_mut(),
            layer_shell: null_mut(),
            layer_shell_ver: 0,
            layer_surface: null_mut(),
            dock_options: None,
            dock_reserved: false,
            granted_backdrop: crate::Backdrop::Opaque,
            backdrop_region: None,
            pending_surface_geometry: true,
            pending_backdrop: false,
            clap_embed: null_mut(),
            clap_embedded: null_mut(),
            zxdg_importer: null_mut(),
            zxdg_imported: null_mut(),
            xdg_activation: null_mut(),
            ext_bg_mgr: null_mut(),
            ext_bg_surf: null_mut(),
            kde_blur_mgr: null_mut(),
            kde_blur: null_mut(),
            viewporter: null_mut(),
            viewport: null_mut(),
            frac_mgr: null_mut(),
            frac_scale: null_mut(),
            xdg_state: Box::into_raw(Box::new(WlXdgState {
                marshal_flags,
                surface: null_mut(),
                compositor_ver: 1,
                input: null_mut(),
                scale: 1.0,
                configured: false,
                configure_seq: 0,
                close_pending: false,
                pending_resize: None,
                bounds_logical: None,
                outputs: WaylandOutputTracker::default(),
                ext_bg_caps: 0,
                layer_configured: None,
                decoration: WaylandDecorationState::new(false, false),
            })),
            input: null_mut(),
            frame_cb: Box::into_raw(Box::new(WlFrameCallbackState::new(proxy_destroy))),
            slots: [ShmSlot::empty(), ShmSlot::empty(), ShmSlot::empty()],
            next_slot: 0,
            last_presented_slot: None,
            last_cpu_present_deferred: false,
            shm_backpressure_waiting: Arc::new(AtomicBool::new(false)),
            shm_redraw_ready: Arc::new(AtomicBool::new(false)),
            buf_w: w,
            buf_h: h,
            host_backdrop_size: None,
            host_backdrop_seq: 0,
            resizable: options.resizable,
            scale: 1.0,
            wake: Arc::new(WakeFd::new()),
            fallback_epoll: None,
            bgra: Vec::new(),
            last_transient: None,
            last_activation_token: None,
            disconnected: false,
            close_pending: false,
            wants_write: false,
            destroyed: false,
            fns,
        };
        let dpy_target = if !queue.is_null()
            && let (Some(cw), Some(psq)) = (fns.proxy_create_wrapper, proxy_set_queue)
        {
            let w_dpy = unsafe { cw(dpy) };
            if !w_dpy.is_null() {
                unsafe { psq(w_dpy, queue) };
                w_dpy
            } else {
                dpy
            }
        } else {
            dpy
        };
        let registry =
            unsafe { marshal_flags(dpy_target, 1, fns.registry_iface, 1, 0, null::<c_void>()) };
        if dpy_target != dpy
            && let Some(wd) = fns.proxy_wrapper_destroy
        {
            unsafe { wd(dpy_target) };
        }
        if registry.is_null() {
            return Err(WindowError::WindowCreateFailed);
        }
        if !queue.is_null()
            && let Some(psq) = proxy_set_queue
        {
            unsafe { psq(registry, queue) };
        }
        win.registry = registry;
        let reg_ptr = Box::into_raw(Box::new(WlRegState {
            marshal_flags,
            proxy_destroy,
            proxy_add_listener,
            proxy_set_queue,
            queue,
            xdg_state: win.xdg_state,
            want_subcompositor: parent_surf != 0,
            want_nested: nested_token.is_some(),
            discovery_done: false,
            added_outputs: Vec::new(),
            removed_names: Vec::new(),
            compositor_iface: fns.compositor_iface,
            shm_iface: fns.shm_iface,
            subcompositor_iface: fns.subcompositor_iface,
            seat_iface: fns.seat_iface,
            output_iface: fns.output_iface,
            cursor_manager: null_mut(),
            data_manager: null_mut(),
            data_version: 0,
            xdg_version: 1,
            compositor: null_mut(),
            compositor_ver: 1,
            shm: null_mut(),
            subcompositor: null_mut(),
            seat: null_mut(),
            seat_ver: 1,
            outputs: Vec::new(),
            xdg_wm_base: null_mut(),
            xdg_decoration_mgr: null_mut(),
            clap_embed: null_mut(),
            zxdg_importer: null_mut(),
            xdg_activation: null_mut(),
            ext_bg_mgr: null_mut(),
            kde_blur_mgr: null_mut(),
            viewporter: null_mut(),
            frac_mgr: null_mut(),
            layer_shell: null_mut(),
            layer_shell_ver: 0,
            xdg_output_mgr: null_mut(),
            xdg_output_mgr_ver: 0,
            text_input_mgr: null_mut(),
        }));
        win.reg_state = reg_ptr;
        let (data_version, xdg_version, seat_ver, xdg_output_mgr_ver, outputs_discovered) = unsafe {
            proxy_add_listener(
                registry,
                (&WL_REGISTRY_LISTENER as *const WlRegistryListener).cast(),
                reg_ptr.cast(),
            );
            let synced = bounded_wayland_sync(dpy, queue, &fns, WAYLAND_INIT_SYNC_TIMEOUT_MS);
            let reg = &mut *reg_ptr;
            reg.discovery_done = true;
            win.compositor = reg.compositor;
            win.compositor_ver = reg.compositor_ver;
            win.shm = reg.shm;
            win.subcompositor = reg.subcompositor;
            win.seat = reg.seat;
            win.cursor_manager = reg.cursor_manager;
            win.data_manager = reg.data_manager;
            win.text_input_mgr = reg.text_input_mgr;
            win.xdg_wm_base = reg.xdg_wm_base;
            win.xdg_decoration_mgr = reg.xdg_decoration_mgr;
            win.clap_embed = reg.clap_embed;
            win.zxdg_importer = reg.zxdg_importer;
            win.xdg_activation = reg.xdg_activation;
            win.ext_bg_mgr = reg.ext_bg_mgr;
            win.kde_blur_mgr = reg.kde_blur_mgr;
            win.viewporter = reg.viewporter;
            win.frac_mgr = reg.frac_mgr;
            win.layer_shell = reg.layer_shell;
            win.layer_shell_ver = reg.layer_shell_ver;
            win.xdg_output_mgr = reg.xdg_output_mgr;
            let outs: Vec<(u32, Ptr, u32)> = std::mem::take(&mut reg.outputs);
            if !synced || win.compositor.is_null() || win.shm.is_null() {
                for (_, op, ov) in outs {
                    if ov >= 3 {
                        marshal_flags(op, 0, null(), ov, WL_MARSHAL_FLAG_DESTROY);
                    } else {
                        proxy_destroy(op);
                    }
                }
                return Err(WindowError::WindowCreateFailed);
            }
            (
                reg.data_version,
                reg.xdg_version,
                reg.seat_ver,
                reg.xdg_output_mgr_ver,
                outs,
            )
        };
        if !queue.is_null()
            && let Some(psq) = proxy_set_queue
        {
            for p in [
                win.compositor,
                win.shm,
                win.subcompositor,
                win.seat,
                win.cursor_manager,
                win.data_manager,
                win.text_input_mgr,
                win.xdg_wm_base,
                win.xdg_decoration_mgr,
                win.clap_embed,
                win.zxdg_importer,
                win.xdg_activation,
                win.ext_bg_mgr,
                win.kde_blur_mgr,
                win.viewporter,
                win.frac_mgr,
                win.layer_shell,
                win.xdg_output_mgr,
            ] {
                if !p.is_null() {
                    unsafe { psq(p, queue) };
                }
            }
            for &(_, op, _) in &outputs_discovered {
                unsafe { psq(op, queue) };
            }
        }
        for (gname, op, ov) in outputs_discovered {
            win.outputs.push(Box::into_raw(Box::new(WlOutputEntry {
                global_name: gname,
                proxy: op,
                ver: ov,
                xdg_output: null_mut(),
                name: None,
                refresh_hz: None,
                xdg_state: null_mut(),
            })));
        }
        win.surface = unsafe {
            marshal_flags(
                win.compositor,
                0,
                fns.surface_iface,
                win.compositor_ver,
                0,
                null::<c_void>(),
            )
        };
        if win.surface.is_null() {
            return Err(WindowError::WindowCreateFailed);
        }
        if !queue.is_null()
            && let Some(psq) = proxy_set_queue
        {
            unsafe { psq(win.surface, queue) };
        }
        if parent_surf != 0 {
            if win.subcompositor.is_null() {
                return Err(WindowError::WindowCreateFailed);
            }
            win.subsurface = unsafe {
                marshal_flags(
                    win.subcompositor,
                    1,
                    fns.subsurface_iface,
                    1,
                    0,
                    null::<c_void>(),
                    win.surface,
                    parent_surf as Ptr,
                )
            };
            if win.subsurface.is_null() {
                return Err(WindowError::WindowCreateFailed);
            }
            if !queue.is_null()
                && let Some(psq) = proxy_set_queue
            {
                unsafe { psq(win.subsurface, queue) };
            }
            // wl_subsurface::set_desync (opcode 5) so embedded frames & frame callbacks commit independently of parent commits.
            unsafe { marshal_flags(win.subsurface, 5, null(), 1, 0) };
        }
        let wl_fd = unsafe { (fns.get_fd)(dpy) };
        if !win.seat.is_null() {
            let mut cursor = PointerCursor::default();
            cursor.init(
                marshal_flags,
                win.cursor_manager,
                win.compositor,
                fns.surface_iface,
                win.compositor_ver,
                win.shm,
            );
            let mut drops = FileDrops::default();
            drops.epoll = create_event_epoll(wl_fd, win.wake.raw());
            if !win.data_manager.is_null() {
                drops.version = data_version;
                drops.device = unsafe {
                    marshal_flags(
                        win.data_manager,
                        1,
                        protocol_interface::<WlDataDevice>(),
                        drops.version,
                        0,
                        null::<c_void>(),
                        win.seat,
                    )
                };
                if !drops.device.is_null()
                    && !queue.is_null()
                    && let Some(psq) = proxy_set_queue
                {
                    unsafe { psq(drops.device, queue) };
                }
            }
            let text_input = if !win.text_input_mgr.is_null() {
                let ti = unsafe {
                    marshal_flags(
                        win.text_input_mgr,
                        1,
                        protocol_interface::<ZwpTextInputV3>(),
                        1,
                        0,
                        null::<c_void>(),
                        win.seat,
                    )
                };
                if !ti.is_null()
                    && !queue.is_null()
                    && let Some(psq) = proxy_set_queue
                {
                    unsafe { psq(ti, queue) };
                }
                ti
            } else {
                null_mut()
            };
            win.input = Box::into_raw(Box::new(WlInputState {
                cursor,
                cursor_manager: win.cursor_manager,
                drops,
                proxy_destroy,
                keymap: None,
                axis: [0.0; 2],
                steps: [None; 2],
                value120: [None; 2],
                surface: win.surface,
                marshal_flags,
                proxy_add_listener,
                pointer_iface: fns.pointer_iface,
                keyboard_iface: fns.keyboard_iface,
                touch_iface: fns.touch_iface,
                touch: null_mut(),
                finger: None,
                pointer: null_mut(),
                keyboard: null_mut(),
                text_input,
                ime: TextInputState::default(),
                repeat: KeyRepeatState::default(),
                seat_ver,
                ptr_on_self: false,
                kb_on_self: false,
                buttons_down: NativeButtons::EMPTY,
                px: 0.0,
                py: 0.0,
                scale_state: ScaleState::new(win.scale),
                pending_preferred_scale: None,
                received_fractional_scale: false,
                mods: NativeMods::default(),
                last_serial: 0,
                last_press_serial: 0,
                last_time: 0,
                outbound_sources: Vec::new(),
                clipboard_sources: Vec::new(),
                events: NativeInputQueue::new(),
                keys: if win.is_nested || !win.subsurface.is_null() || !win.clap_embedded.is_null()
                {
                    crate::keys::KeyGate::new_hosted()
                } else {
                    crate::keys::KeyGate::default()
                },
                raw_mods: 0,
                xdg_toplevel: null_mut(),
                seat: win.seat,
                csd_active: false,
                csd_resizable: options.resizable,
                csd_maximized_or_fullscreen: false,
                logical_size: (w.max(1) as f32, h.max(1) as f32),
            }));
            unsafe {
                let device = (*win.input).drops.device;
                if !device.is_null() {
                    proxy_add_listener(
                        device,
                        wayland_input::data_device_listener(),
                        win.input.cast(),
                    );
                }
                if !text_input.is_null() {
                    proxy_add_listener(
                        text_input,
                        (&ZWP_TEXT_INPUT_V3_LISTENER as *const ZwpTextInputV3Listener).cast(),
                        win.input.cast(),
                    );
                }
                proxy_add_listener(
                    win.seat,
                    (&WL_SEAT_LISTENER as *const WlSeatListener).cast(),
                    win.input.cast(),
                );
            }
        } else {
            win.fallback_epoll = create_event_epoll(wl_fd, win.wake.raw());
        }
        unsafe {
            (*win.xdg_state).surface = win.surface;
            (*win.xdg_state).compositor_ver = win.compositor_ver;
            (*win.xdg_state).input = win.input;
            (*win.xdg_state).scale = win.scale;
            proxy_add_listener(
                win.surface,
                (&WL_SURFACE_LISTENER as *const WlSurfaceListener).cast(),
                win.xdg_state.cast(),
            );
            for &entry in &win.outputs {
                let op = (*entry).proxy;
                let gname = (*entry).global_name;
                (*win.xdg_state).outputs.register(gname, op as usize);
                let xdg_out = if !win.xdg_output_mgr.is_null() && xdg_output_mgr_ver >= 2 {
                    let xo = marshal_flags(
                        win.xdg_output_mgr,
                        1,
                        protocol_interface::<ZxdgOutputV1>(),
                        xdg_output_mgr_ver,
                        0,
                        null::<c_void>(),
                        op,
                    );
                    if !xo.is_null()
                        && !queue.is_null()
                        && let Some(psq) = proxy_set_queue
                    {
                        psq(xo, queue);
                    }
                    xo
                } else {
                    null_mut()
                };
                (*entry).xdg_output = xdg_out;
                (*entry).xdg_state = win.xdg_state;
                proxy_add_listener(
                    op,
                    (&WL_OUTPUT_LISTENER as *const WlOutputListener).cast(),
                    entry.cast(),
                );
                if !xdg_out.is_null() {
                    proxy_add_listener(
                        xdg_out,
                        (&ZXDG_OUTPUT_LISTENER as *const ZxdgOutputListener).cast(),
                        entry.cast(),
                    );
                }
            }
            if !win.viewporter.is_null() {
                win.viewport = marshal_flags(
                    win.viewporter,
                    1,
                    protocol_interface::<WpViewport>(),
                    1,
                    0,
                    null::<c_void>(),
                    win.surface,
                );
                if !win.viewport.is_null()
                    && !queue.is_null()
                    && let Some(psq) = proxy_set_queue
                {
                    psq(win.viewport, queue);
                }
            }
            if !win.frac_mgr.is_null() && !win.viewport.is_null() {
                win.frac_scale = marshal_flags(
                    win.frac_mgr,
                    1,
                    protocol_interface::<WpFractionalScaleV1>(),
                    1,
                    0,
                    null::<c_void>(),
                    win.surface,
                );
                if !win.frac_scale.is_null() {
                    if !queue.is_null()
                        && let Some(psq) = proxy_set_queue
                    {
                        psq(win.frac_scale, queue);
                    }
                    proxy_add_listener(
                        win.frac_scale,
                        (&WP_FRAC_SCALE_LISTENER as *const WpFracScaleListener).cast(),
                        win.input.cast(),
                    );
                }
            }
        }
        if parent_surf == 0
            && nested_token.is_none()
            && let Some(opts) = options.dock.as_ref()
        {
            let mut clamped =
                crate::shell::DockOptions::new(opts.edge, opts.thickness_px, opts.output.clone());
            clamped.namespace = opts.namespace.clone();
            if !win.outputs.is_empty() && clamped.output.is_some() {
                // Bounded sync to resolve wl_output::name before binding layer_surface to a named output.
                let _ =
                    unsafe { bounded_wayland_sync(dpy, queue, &fns, WAYLAND_INIT_SYNC_TIMEOUT_MS) };
            }
            if !win.layer_shell.is_null() {
                let target_out = clamped
                    .output
                    .as_deref()
                    .and_then(|want| {
                        win.outputs.iter().find_map(|&ep| {
                            let e = unsafe { &*ep };
                            (e.name.as_deref() == Some(want)).then_some(e.proxy)
                        })
                    })
                    .unwrap_or(null_mut());
                let ns_str =
                    super::dock::wayland_layer_namespace(title, clamped.namespace.as_deref());
                let ns = std::ffi::CString::new(ns_str).unwrap_or_else(|_| c"morf-dock".to_owned());
                unsafe {
                    let ls = marshal_flags(
                        win.layer_shell,
                        0,
                        protocol_interface::<ZwlrLayerSurfaceV1>(),
                        win.layer_shell_ver,
                        0,
                        null::<c_void>(),
                        win.surface,
                        target_out,
                        2u32,
                        ns.as_ptr(),
                    );
                    if !ls.is_null() {
                        win.layer_surface = ls;
                        win.assign_queue(ls);
                        proxy_add_listener(
                            ls,
                            (&ZWLR_LAYER_SURFACE_LISTENER as *const ZwlrLayerSurfaceListener)
                                .cast(),
                            win.xdg_state.cast(),
                        );
                        let (anchor, lw, lh, zone) =
                            super::dock::wayland_layer_spec(clamped.edge, clamped.thickness_px);
                        marshal_flags(ls, 0, null(), win.layer_shell_ver, 0, lw, lh);
                        marshal_flags(ls, 1, null(), win.layer_shell_ver, 0, anchor);
                        marshal_flags(ls, 2, null(), win.layer_shell_ver, 0, zone);
                        let kb_mode: u32 = if win.layer_shell_ver >= 4 { 2 } else { 0 };
                        marshal_flags(ls, 4, null(), win.layer_shell_ver, 0, kb_mode);
                        marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                        // Non-blocking flush + async readiness: layer_surface configure arrives via
                        // the normal event loop instead of blocking the DAW UI thread on roundtrip.
                        win.readiness = WaylandSurfaceReadiness::AwaitingInitialConfigure;
                        win.flush_track();
                        let _ = win.dispatch_with_timeout(Some(0));
                        win.readiness.on_configure((*win.xdg_state).configured);
                        win.dock_reserved = true;
                    }
                }
            }
            win.dock_options = Some(clamped);
        }
        if let Some(tok) = nested_token {
            if win.clap_embed.is_null() {
                return Err(WindowError::WindowCreateFailed);
            }
            let Ok(ctok) = std::ffi::CString::new(tok) else {
                return Err(WindowError::WindowCreateFailed);
            };
            unsafe {
                let emb = marshal_flags(
                    win.clap_embed,
                    1,
                    (&CLAP_EMBEDDED_IFACE as *const WlInterface).cast(),
                    1,
                    0,
                    null::<c_void>(),
                    win.surface,
                    ctok.as_ptr(),
                );
                if emb.is_null() {
                    return Err(WindowError::WindowCreateFailed);
                }
                win.clap_embedded = emb;
                proxy_add_listener(
                    emb,
                    (&CLAP_EMBEDDED_LISTENER as *const ClapEmbeddedListener).cast(),
                    win.xdg_state.cast(),
                );
                marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                // Non-blocking flush + immediate zero-timeout drain: never stall the DAW UI thread.
                win.flush_track();
                let _ = win.dispatch_with_timeout(Some(0));
                if (*win.xdg_state).close_pending {
                    return Err(WindowError::WindowCreateFailed);
                }
            }
        } else if !win.dock_reserved && parent_surf == 0 && !win.xdg_wm_base.is_null() {
            unsafe {
                proxy_add_listener(
                    win.xdg_wm_base,
                    (&XDG_WM_BASE_LISTENER as *const XdgWmBaseListener).cast(),
                    win.xdg_state.cast(),
                );
                let xdg_surf = marshal_flags(
                    win.xdg_wm_base,
                    2,
                    protocol_interface::<
                        wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface,
                    >(),
                    xdg_version,
                    0,
                    null::<c_void>(),
                    win.surface,
                );
                if !xdg_surf.is_null() {
                    win.assign_queue(xdg_surf);
                    win.xdg_surface = xdg_surf;
                    proxy_add_listener(
                        xdg_surf,
                        (&XDG_SURFACE_LISTENER as *const XdgSurfaceListener).cast(),
                        win.xdg_state.cast(),
                    );
                    let toplevel = marshal_flags(
                        xdg_surf,
                        1,
                        protocol_interface::<
                            wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
                        >(),
                        xdg_version,
                        0,
                        null::<c_void>(),
                    );
                    if !toplevel.is_null() {
                        win.assign_queue(toplevel);
                        win.xdg_toplevel = toplevel;
                        proxy_add_listener(
                            toplevel,
                            (&XDG_TOPLEVEL_LISTENER as *const XdgToplevelListener).cast(),
                            win.xdg_state.cast(),
                        );
                        if let Ok(ttl) = std::ffi::CString::new(title) {
                            marshal_flags(toplevel, 2, null(), 1, 0, ttl.as_ptr());
                        }
                        if !win.xdg_decoration_mgr.is_null() {
                            let deco = marshal_flags(
                                win.xdg_decoration_mgr,
                                1,
                                protocol_interface::<ZxdgToplevelDecorationV1>(),
                                1,
                                0,
                                null::<c_void>(),
                                toplevel,
                            );
                            if !deco.is_null() {
                                win.assign_queue(deco);
                                win.xdg_decoration = deco;
                                proxy_add_listener(
                                    deco,
                                    (&ZXDG_TOPLEVEL_DECORATION_LISTENER
                                        as *const ZxdgToplevelDecorationListener)
                                        .cast(),
                                    win.xdg_state.cast(),
                                );
                                // Request Server-Side Decorations (`mode = 2`) before initial commit.
                                marshal_flags(deco, 1, null(), 1, 0, 2u32);
                                (*win.xdg_state).decoration =
                                    WaylandDecorationState::new(true, true);
                            } else {
                                (*win.xdg_state).decoration =
                                    WaylandDecorationState::new(false, false);
                            }
                        } else {
                            (*win.xdg_state).decoration = WaylandDecorationState::new(false, false);
                        }
                        if !win.input.is_null() {
                            (*win.input).xdg_toplevel = toplevel;
                            (*win.input).csd_active =
                                (*win.xdg_state).decoration.needs_csd_chrome();
                            (*win.input).csd_resizable = options.resizable;
                        }
                    }
                    marshal_flags(win.surface, 6, null(), win.compositor_ver, 0);
                    // Non-blocking flush + async readiness: xdg_surface::configure transitions
                    // `readiness` -> `Ready` in `poll_events` / `present_rgba8` without blocking init.
                    win.readiness = WaylandSurfaceReadiness::AwaitingInitialConfigure;
                    win.flush_track();
                    let _ = win.dispatch_with_timeout(Some(0));
                    win.readiness.on_configure((*win.xdg_state).configured);
                }
            }
        } else if !win.dock_reserved
            && (!win.outputs.is_empty()
                || !win.ext_bg_mgr.is_null()
                || !win.input.is_null()
                || !win.frac_scale.is_null())
        {
            // Non-blocking flush + zero-timeout drain; any late scale/output/seat events arrive
            // through the regular event loop.
            win.flush_track();
            let _ = win.dispatch_with_timeout(Some(0));
        }
        let pref = (!win.input.is_null())
            .then(|| unsafe { (*win.input).pending_preferred_scale.take() })
            .flatten();
        if let Some(s) = pref {
            if !win.input.is_null() {
                unsafe {
                    (*win.input)
                        .events
                        .retain(|e| !matches!(e, NativeEvent::ScaleChanged(_)));
                    (*win.input).scale_state = ScaleState::new(s);
                }
            }
            win.set_scale(s);
        } else {
            let out_scale = unsafe { (*win.xdg_state).outputs.effective_scale() };
            let _ = unsafe { (*win.xdg_state).outputs.take_scale_dirty() };
            if out_scale > 1 {
                let s = f64::from(out_scale);
                if !win.input.is_null() {
                    unsafe {
                        (*win.input).scale_state = ScaleState::new(s);
                    }
                }
                win.set_scale(s);
            } else {
                win.pending_surface_geometry = true;
            }
        }
        if let Some((cw, ch)) = unsafe { (*win.xdg_state).layer_configured } {
            let s = if win.scale.is_finite() && win.scale > 0.0 {
                win.scale
            } else {
                1.0
            };
            (w, h) = (
                (f64::from(cw) * s).round().max(1.0) as u32,
                (f64::from(ch) * s).round().max(1.0) as u32,
            );
            (win.buf_w, win.buf_h) = (w, h);
            win.pending_surface_geometry = true;
            unsafe {
                (*win.xdg_state).pending_resize = None;
                if !win.input.is_null() {
                    (*win.input)
                        .events
                        .retain(|e| !matches!(e, NativeEvent::Resize(..)));
                }
            }
        }
        // CPU `wl_shm` buffers are allocated lazily inside `present_rgba8` so GPU/Vulkan
        // windows avoid allocating unused shared-memory pools on open or resize.
        if parent_surf == 0 && nested_token.is_none() {
            let _ = win.set_backdrop(options.backdrop);
            if !options.resizable || options.limits != super::WindowResizeLimits::default() {
                win.set_resize_limits(options.limits);
            }
        }
        win.flush_track();
        Ok(win)
    }

    pub(super) fn assign_queue(&self, proxy: Ptr) {
        if !proxy.is_null()
            && !self.queue.is_null()
            && let Some(psq) = self.fns.proxy_set_queue
        {
            unsafe { psq(proxy, self.queue) };
        }
    }

    pub(super) fn sweep_outbound_sources(&mut self, force_all: bool) -> bool {
        if self.input.is_null() {
            return false;
        }
        let st = unsafe { &mut *self.input };
        super::dnd_outbound::sweep_outbound_sources(
            &mut st.outbound_sources,
            self.fns.marshal_flags,
            force_all,
        )
    }

    fn sweep_removed_globals(&mut self) {
        if self.reg_state.is_null() {
            return;
        }
        let (added, removed): (Vec<*mut WlOutputEntry>, Vec<u32>) = unsafe {
            let reg = &mut *self.reg_state;
            (
                std::mem::take(&mut reg.added_outputs),
                std::mem::take(&mut reg.removed_names),
            )
        };
        self.outputs.extend(added);
        if removed.is_empty() {
            return;
        }
        let mf = self.fns.marshal_flags;
        let mut idx = 0;
        while idx < self.outputs.len() {
            let entry_ptr = self.outputs[idx];
            let gname = unsafe { (*entry_ptr).global_name };
            if removed.contains(&gname) {
                self.outputs.swap_remove(idx);
                if !self.xdg_state.is_null() {
                    unsafe { (*self.xdg_state).outputs.remove_by_global_name(gname) };
                }
                unsafe {
                    let entry = Box::from_raw(entry_ptr);
                    if !entry.xdg_output.is_null() {
                        mf(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                    }
                    if !entry.proxy.is_null() {
                        if entry.ver >= 3 {
                            mf(entry.proxy, 0, null(), entry.ver, WL_MARSHAL_FLAG_DESTROY);
                        } else {
                            (self.fns.proxy_destroy)(entry.proxy);
                        }
                    }
                }
            } else {
                idx += 1;
            }
        }
    }

    fn active_epoll(&self) -> Option<&OwnedFd> {
        if !self.input.is_null()
            && let Some(ep) = &unsafe { &*self.input }.drops.epoll
        {
            return Some(ep);
        }
        self.fallback_epoll.as_ref()
    }

    pub(super) fn flush_track(&mut self) -> c_int {
        let rc = unsafe { (self.fns.flush)(self.dpy) };
        let blocked =
            rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        if self.wants_write != blocked
            && let Some(ep) = self.active_epoll()
        {
            let fd = unsafe { BorrowedFd::borrow_raw((self.fns.get_fd)(self.dpy)) };
            let mut flags = epoll::EventFlags::IN;
            if blocked {
                flags |= epoll::EventFlags::OUT;
            }
            let _ = epoll::modify(ep, fd, epoll::EventData::new_u64(0), flags);
        }
        self.wants_write = blocked;
        rc
    }

    pub(super) fn event_fd(&self) -> Option<c_int> {
        if let Some(ep) = self.active_epoll() {
            return Some(ep.as_raw_fd());
        }
        let fd = unsafe { (self.fns.get_fd)(self.dpy) };
        (fd >= 0).then_some(fd)
    }

    /// Requests a compositor-paced `wl_surface::frame` `VSync` callback if none is
    /// currently pending. Must be followed by `wl_surface::commit` (opcode 6).
    fn arm_frame_callback(&mut self) -> bool {
        if self.surface.is_null()
            || self.fns.callback_iface.is_null()
            || self.frame_cb.is_null()
            || self.disconnected
        {
            return false;
        }
        let st = unsafe { &mut *self.frame_cb };
        if !st.pending_cb.is_null() {
            return false;
        }
        // wl_surface::frame (opcode 3) creates a new `wl_callback` proxy.
        let cb = unsafe {
            (self.fns.marshal_flags)(
                self.surface,
                3,
                self.fns.callback_iface,
                self.compositor_ver,
                0,
                null::<c_void>(),
            )
        };
        if cb.is_null() {
            return false;
        }
        self.assign_queue(cb);
        unsafe {
            (self.fns.proxy_add_listener)(
                cb,
                (&WL_CALLBACK_LISTENER as *const WlCallbackListener).cast(),
                self.frame_cb.cast(),
            )
        };
        st.pending_cb = cb;
        true
    }

    pub(super) fn set_cursor(&mut self, requested: NativeCursor) {
        if self.input.is_null() || self.disconnected {
            return;
        }
        let st = unsafe { &mut *self.input };
        st.cursor.requested = requested;
        if st.ptr_on_self {
            st.cursor
                .apply(self.fns.marshal_flags, st.pointer, st.seat_ver);
            self.flush_track();
        }
    }

    pub(super) fn set_ime_cursor_rect(&mut self, rect: Option<crate::LogicalRect>) {
        if self.input.is_null() || self.disconnected {
            return;
        }
        let st = unsafe { &mut *self.input };
        st.ime.cursor_rect = rect;
        st.apply_text_input_state();
        self.flush_track();
    }

    pub(super) fn set_keyboard_focus(&mut self, focused: bool) {
        if self.input.is_null() || self.disconnected {
            return;
        }
        let st = unsafe { &mut *self.input };
        if !focused {
            st.reset_input(ResetReason::FocusLost);
            if st.ime.enabled && !st.text_input.is_null() {
                unsafe {
                    (self.fns.marshal_flags)(st.text_input, 2, null(), 1, 0); // zwp_text_input_v3::disable
                    (self.fns.marshal_flags)(st.text_input, 7, null(), 1, 0); // zwp_text_input_v3::commit
                }
                st.ime.enabled = false;
                st.ime.last_sent_rect = None;
                self.flush_track();
            }
        } else {
            st.apply_text_input_state();
            if let Some(tok) = self.last_activation_token.clone() {
                let _ = self.set_activation_token(&tok);
            } else {
                self.flush_track();
            }
        }
    }

    pub(super) fn wants_write(&self) -> bool {
        self.wants_write && self.active_epoll().is_none()
    }
    pub(super) fn last_input_stamp(&self) -> (u32, u32) {
        if self.input.is_null() {
            (0, 0)
        } else {
            unsafe { ((*self.input).last_serial, (*self.input).last_time) }
        }
    }
    pub(super) fn set_sync(&mut self, sync: bool) {
        if !self.subsurface.is_null() {
            unsafe {
                (self.fns.marshal_flags)(self.subsurface, if sync { 4 } else { 5 }, null(), 1, 0)
            };
            self.flush_track();
        }
    }
    pub(super) fn set_title(&mut self, title: &str) {
        if !self.xdg_toplevel.is_null()
            && let Ok(ttl) = std::ffi::CString::new(title)
        {
            unsafe { (self.fns.marshal_flags)(self.xdg_toplevel, 2, null(), 1, 0, ttl.as_ptr()) };
            self.flush_track();
        }
    }
    pub(super) fn set_min_size(&mut self, min: Option<(u32, u32)>) {
        if self.xdg_toplevel.is_null() || self.disconnected {
            return;
        }
        let s = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        let (lw, lh) = min.map_or((0i32, 0i32), |(w, h)| {
            (
                (f64::from(w) / s).ceil().max(1.0) as i32,
                (f64::from(h) / s).ceil().max(1.0) as i32,
            )
        });
        // xdg_toplevel::set_min_size (opcode 8) takes logical surface coordinates; (0, 0) clears.
        unsafe { (self.fns.marshal_flags)(self.xdg_toplevel, 8, null(), 1, 0, lw, lh) };
        self.flush_track();
    }

    pub(super) fn set_resize_limits(&mut self, limits: super::WindowResizeLimits) {
        if self.xdg_toplevel.is_null() || self.disconnected {
            return;
        }
        let (min_lw, min_lh, max_lw, max_lh) = if !self.resizable {
            let (lw, lh) = self.content_logical_size();
            let lw = i32::try_from(lw.max(1)).unwrap_or(i32::MAX);
            let lh = i32::try_from(lh.max(1)).unwrap_or(i32::MAX);
            (lw, lh, lw, lh)
        } else {
            let (min_w, min_h) = limits.min_size.unwrap_or((0, 0));
            let (max_w, max_h) = limits.max_size.unwrap_or((0, 0));
            let to_i32 = |v: u32| {
                if v == u32::MAX {
                    0
                } else {
                    i32::try_from(v).unwrap_or(i32::MAX)
                }
            };
            (to_i32(min_w), to_i32(min_h), to_i32(max_w), to_i32(max_h))
        };
        // xdg_toplevel::set_max_size (opcode 7) and set_min_size (opcode 8) take logical coordinates.
        unsafe {
            (self.fns.marshal_flags)(self.xdg_toplevel, 7, null(), 1, 0, max_lw, max_lh);
            (self.fns.marshal_flags)(self.xdg_toplevel, 8, null(), 1, 0, min_lw, min_lh);
        }
        self.flush_track();
    }

    pub(super) fn content_logical_size(&self) -> (u32, u32) {
        let s = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale.clamp(0.25, 8.0)
        } else {
            1.0
        };
        (
            (f64::from(self.buf_w.max(1)) / s).round().max(1.0) as u32,
            (f64::from(self.buf_h.max(1)) / s).round().max(1.0) as u32,
        )
    }
    pub(super) fn set_transient(&mut self, handle: &str) -> bool {
        self.last_transient = Some(handle.to_owned());
        if self.zxdg_importer.is_null() || self.xdg_toplevel.is_null() {
            return false;
        }
        let Ok(ch) = std::ffi::CString::new(handle) else {
            return false;
        };
        unsafe {
            if !self.zxdg_imported.is_null() {
                (self.fns.marshal_flags)(self.zxdg_imported, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.zxdg_imported = null_mut();
            }
            let imp = (self.fns.marshal_flags)(
                self.zxdg_importer,
                1,
                protocol_interface::<
                    wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::ZxdgImportedV2,
                >(),
                1,
                0,
                null::<c_void>(),
                ch.as_ptr(),
            );
            if imp.is_null() {
                return false;
            }
            self.zxdg_imported = imp;
            (self.fns.marshal_flags)(imp, 1, null(), 1, 0, self.surface);
        }
        self.flush_track();
        true
    }
    pub(super) fn set_activation_token(&mut self, token: &str) -> bool {
        self.last_activation_token = Some(token.to_owned());
        if self.xdg_activation.is_null() || self.surface.is_null() {
            return false;
        }
        let Ok(ct) = std::ffi::CString::new(token) else {
            return false;
        };
        unsafe {
            (self.fns.marshal_flags)(
                self.xdg_activation,
                2,
                null(),
                1,
                0,
                ct.as_ptr(),
                self.surface,
            )
        };
        self.flush_track();
        true
    }
    pub(super) fn work_area(&self) -> Option<(i32, i32, u32, u32)> {
        if self.xdg_state.is_null() {
            return None;
        }
        let st = unsafe { &*self.xdg_state };
        if let Some((w, h)) = st.bounds_logical {
            return Some((0, 0, w, h));
        }
        st.outputs.effective_phys().map(|(pw, ph)| {
            let s = f64::from(st.outputs.effective_scale().max(1));
            (
                0,
                0,
                (f64::from(pw) / s).floor().max(1.0) as u32,
                (f64::from(ph) / s).floor().max(1.0) as u32,
            )
        })
    }
    pub(super) fn refresh_hz(&self) -> f64 {
        if self.xdg_state.is_null() {
            return 60.0;
        }
        let hz = unsafe { (*self.xdg_state).outputs.effective_refresh_hz() };
        if hz.is_finite() && (20.0..=1000.0).contains(&hz) {
            hz
        } else {
            60.0
        }
    }
    pub(super) fn window_caps(&self) -> crate::WindowCaps {
        if self.is_nested || self.xdg_wm_base.is_null() {
            return crate::WindowCaps {
                windows: false,
                transient: false,
                positioning: false,
                backdrop: crate::Backdrop::Opaque,
            };
        }
        let has_ext_blur = !self.ext_bg_mgr.is_null()
            && !self.xdg_state.is_null()
            && (unsafe { (*self.xdg_state).ext_bg_caps } & 1) != 0;
        let backdrop = if has_ext_blur || !self.kde_blur_mgr.is_null() {
            crate::Backdrop::Frosted
        } else {
            crate::Backdrop::Translucent
        };
        let transient = !self.xdg_toplevel.is_null()
            || (!self.zxdg_importer.is_null() && self.last_transient.is_some());
        crate::WindowCaps {
            windows: true,
            transient,
            positioning: false,
            backdrop,
        }
    }
    pub(super) fn granted_backdrop(&self) -> crate::Backdrop {
        self.granted_backdrop
    }
    pub(super) fn set_backdrop(&mut self, requested: crate::Backdrop) -> crate::Backdrop {
        let g = crate::Backdrop::grant(requested, self.window_caps());
        self.granted_backdrop = g;
        self.backdrop_region = None;
        self.pending_backdrop = true;
        g
    }
    fn make_surface_region(&self, lw: i32, lh: i32) -> Ptr {
        let r = unsafe {
            (self.fns.marshal_flags)(
                self.compositor,
                1,
                self.fns.region_iface,
                self.compositor_ver,
                0,
                null::<c_void>(),
            )
        };
        if !r.is_null() {
            self.assign_queue(r);
            unsafe { (self.fns.marshal_flags)(r, 1, null(), 1, 0, 0i32, 0i32, lw, lh) };
        }
        r
    }
    fn set_backdrop_region(&mut self, backdrop: crate::Backdrop, lw: i32, lh: i32) -> bool {
        let r = self.make_surface_region(lw, lh);
        if r.is_null() {
            return false;
        }
        let applied = match backdrop {
            crate::Backdrop::Opaque => {
                unsafe {
                    (self.fns.marshal_flags)(self.surface, 4, null(), self.compositor_ver, 0, r)
                };
                true
            }
            crate::Backdrop::Frosted => {
                if !self.ext_bg_surf.is_null() {
                    unsafe { (self.fns.marshal_flags)(self.ext_bg_surf, 1, null(), 1, 0, r) };
                    true
                } else if !self.kde_blur.is_null() {
                    unsafe {
                        (self.fns.marshal_flags)(self.kde_blur, 1, null(), 1, 0, r);
                        (self.fns.marshal_flags)(self.kde_blur, 0, null(), 1, 0);
                    }
                    true
                } else {
                    false
                }
            }
            crate::Backdrop::Translucent => false,
        };
        unsafe { (self.fns.marshal_flags)(r, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY) };
        if applied {
            self.backdrop_region = Some((lw, lh));
        }
        applied
    }
    fn apply_backdrop(&mut self, backdrop: crate::Backdrop) {
        if self.surface.is_null() || self.fns.region_iface.is_null() {
            return;
        }
        unsafe {
            if !self.ext_bg_surf.is_null() {
                (self.fns.marshal_flags)(self.ext_bg_surf, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.ext_bg_surf = null_mut();
            }
            if !self.kde_blur.is_null() {
                (self.fns.marshal_flags)(self.kde_blur, 2, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.kde_blur = null_mut();
            }
        }
        self.backdrop_region = None;
        let (lw, lh) = wayland_surface_logical_extent(self.buf_w, self.buf_h, self.scale);
        match backdrop {
            crate::Backdrop::Opaque => {
                let _ = self.set_backdrop_region(backdrop, lw, lh);
            }
            crate::Backdrop::Translucent => {
                unsafe {
                    (self.fns.marshal_flags)(
                        self.surface,
                        4,
                        null(),
                        self.compositor_ver,
                        0,
                        null::<c_void>(),
                    )
                };
            }
            crate::Backdrop::Frosted => {
                unsafe {
                    (self.fns.marshal_flags)(
                        self.surface,
                        4,
                        null(),
                        self.compositor_ver,
                        0,
                        null::<c_void>(),
                    )
                };
                if !self.ext_bg_mgr.is_null()
                    && !self.xdg_state.is_null()
                    && (unsafe { (*self.xdg_state).ext_bg_caps } & 1) != 0
                {
                    let s = unsafe {
                        (self.fns.marshal_flags)(self.ext_bg_mgr, 1, protocol_interface::<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>(), 1, 0, null::<c_void>(), self.surface)
                    };
                    if !s.is_null() {
                        self.assign_queue(s);
                        self.ext_bg_surf = s;
                    }
                } else if !self.kde_blur_mgr.is_null() {
                    let b = unsafe {
                        (self.fns.marshal_flags)(
                            self.kde_blur_mgr,
                            0,
                            (&KDE_BLUR_IFACE as *const WlInterface).cast(),
                            1,
                            0,
                            null::<c_void>(),
                            self.surface,
                        )
                    };
                    if !b.is_null() {
                        self.assign_queue(b);
                        self.kde_blur = b;
                    }
                }
                let _ = self.set_backdrop_region(backdrop, lw, lh);
            }
        }
    }
    fn sync_backdrop_region(&mut self) {
        if self.surface.is_null()
            || self.fns.region_iface.is_null()
            || !self.subsurface.is_null()
            || self.is_nested
        {
            return;
        }
        if let Some((lw, lh)) = plan_backdrop_region(
            self.granted_backdrop,
            self.buf_w,
            self.buf_h,
            self.scale,
            self.backdrop_region,
        ) {
            let _ = self.set_backdrop_region(self.granted_backdrop, lw, lh);
        }
    }
    pub(super) fn activate_with(
        &mut self,
        requestor_surface: Ptr,
        host_token: Option<&str>,
        intent: &crate::UserIntent,
    ) -> bool {
        if self.xdg_activation.is_null() || self.surface.is_null() {
            return false;
        }
        if let Some(tok) = host_token.or(self.last_activation_token.as_deref())
            && let Ok(ct) = std::ffi::CString::new(tok)
        {
            unsafe {
                (self.fns.marshal_flags)(
                    self.xdg_activation,
                    2,
                    null(),
                    1,
                    0,
                    ct.as_ptr(),
                    self.surface,
                )
            };
            self.flush_track();
            return true;
        }
        let tok_obj = unsafe {
            (self.fns.marshal_flags)(self.xdg_activation, 1, protocol_interface::<wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1>(), 1, 0, null::<c_void>())
        };
        if tok_obj.is_null() {
            return false;
        }
        if !self.queue.is_null()
            && let Some(psq) = self.fns.proxy_set_queue
        {
            unsafe { psq(tok_obj, self.queue) };
        }
        let ctx = Box::into_raw(Box::new(WlActDone {
            marshal_flags: self.fns.marshal_flags,
            activation: self.xdg_activation,
            target_surface: self.surface,
        }));
        unsafe {
            (self.fns.proxy_add_listener)(
                tok_obj,
                (&XDG_ACT_TOKEN_LISTENER as *const XdgActTokenListener).cast(),
                ctx.cast(),
            );
            if !self.seat.is_null() && intent.serial() != 0 {
                (self.fns.marshal_flags)(tok_obj, 0, null(), 1, 0, intent.serial(), self.seat);
            }
            if !requestor_surface.is_null() {
                (self.fns.marshal_flags)(tok_obj, 2, null(), 1, 0, requestor_surface);
            }
            (self.fns.marshal_flags)(tok_obj, 3, null(), 1, 0);
        }
        self.flush_track();
        true
    }
    fn requires_shell_configure(&self) -> bool {
        !self.xdg_surface.is_null() || !self.layer_surface.is_null()
    }

    pub(super) fn surface_ready(&self) -> bool {
        self.readiness.can_commit_buffer()
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        if self.surface.is_null() {
            return;
        }
        let requires_shell = self.requires_shell_configure();
        let mut xdg_configured = if !self.xdg_state.is_null() {
            unsafe { (*self.xdg_state).configured }
        } else {
            false
        };
        let action = wayland_set_visible_transition(
            &mut self.readiness,
            &mut xdg_configured,
            requires_shell,
            visible,
        );
        if !self.xdg_state.is_null() {
            unsafe { (*self.xdg_state).configured = xdg_configured };
        }
        match action {
            WaylandVisibilityAction::Unmap => {
                unsafe {
                    (self.fns.marshal_flags)(
                        self.surface,
                        1,
                        null(),
                        self.compositor_ver,
                        0,
                        null::<c_void>(),
                        0i32,
                        0i32,
                    );
                    (self.fns.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                }
                self.flush_track();
            }
            WaylandVisibilityAction::RequestRemapConfigure => {
                // Remapping an unmapped xdg/layer surface requires a fresh empty commit +
                // configure/ack_configure handshake before attaching any CPU or GPU buffer.
                unsafe {
                    (self.fns.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                }
                self.flush_track();
                if !self.disconnected {
                    let _ = self.dispatch_with_timeout(Some(0));
                }
                if !self.xdg_state.is_null() {
                    let configured = unsafe { (*self.xdg_state).configured };
                    if self.readiness.on_configure(configured) && !self.input.is_null() {
                        unsafe { (*self.input).events.push(NativeEvent::Expose) };
                    }
                }
            }
            WaylandVisibilityAction::ReattachOrExpose => {
                if requires_shell {
                    // Already configured shell surface: request a redraw instead of attaching a
                    // stale CPU shm buffer over a potentially Vulkan-owned surface.
                    if !self.input.is_null() {
                        unsafe { (*self.input).events.push(NativeEvent::Expose) };
                    }
                } else if let Some(prev) = self.last_presented_slot
                    && !self.slots[prev].buffer.is_null()
                {
                    unsafe {
                        (self.fns.marshal_flags)(
                            self.surface,
                            1,
                            null(),
                            self.compositor_ver,
                            0,
                            self.slots[prev].buffer,
                            0i32,
                            0i32,
                        );
                        (self.fns.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
                    }
                    self.flush_track();
                }
            }
        }
    }
    pub(super) fn open_top_level(
        &self,
        req: &crate::WindowRequest,
        intent: &crate::UserIntent,
    ) -> Result<(Self, crate::Backdrop), WindowError> {
        let caps = self.window_caps();
        if !caps.windows {
            return Err(WindowError::WindowCreateFailed);
        }
        let granted = crate::Backdrop::grant(req.backdrop, caps);
        let wa = self.work_area().map(|(_, _, w, h)| (w, h));
        let (lw, lh) = crate::clamp_size_to_bounds(req.size, req.min_size, None, wa);
        let s = self.scale.clamp(0.25, 8.0);
        let (pw, ph) = (
            ((f64::from(lw) * s).round().max(1.0)) as u32,
            ((f64::from(lh) * s).round().max(1.0)) as u32,
        );
        let mut child = Self::open_inner(
            Some(self.dpy as usize),
            0,
            None,
            pw,
            ph,
            &req.title,
            &super::WindowOpenOptions {
                dock: None,
                backdrop: granted,
                resizable: req.resizable,
                ..super::WindowOpenOptions::default()
            },
        )?;
        if (child.scale - 1.0).abs() <= f64::EPSILON && (s - 1.0).abs() > f64::EPSILON {
            child.set_scale(s);
        } else if (child.scale - s).abs() > 1e-4 {
            let cs = child.scale.clamp(0.25, 8.0);
            child.resize(
                (f64::from(lw) * cs).round().max(1.0) as u32,
                (f64::from(lh) * cs).round().max(1.0) as u32,
            );
        }
        if !child.xdg_toplevel.is_null() {
            if !self.xdg_toplevel.is_null() {
                unsafe {
                    (child.fns.marshal_flags)(
                        child.xdg_toplevel,
                        1,
                        null(),
                        1,
                        0,
                        self.xdg_toplevel,
                    )
                };
            } else if let Some(h) = &self.last_transient {
                let _ = child.set_transient(h);
            }
            let (mw, mh) = (req.min_size.0.max(1) as i32, req.min_size.1.max(1) as i32);
            unsafe { (child.fns.marshal_flags)(child.xdg_toplevel, 8, null(), 1, 0, mw, mh) };
            if !req.resizable {
                unsafe {
                    (child.fns.marshal_flags)(
                        child.xdg_toplevel,
                        8,
                        null(),
                        1,
                        0,
                        lw as i32,
                        lh as i32,
                    );
                    (child.fns.marshal_flags)(
                        child.xdg_toplevel,
                        7,
                        null(),
                        1,
                        0,
                        lw as i32,
                        lh as i32,
                    );
                }
            }
        }
        let granted = child.granted_backdrop();
        if req.focus {
            let _ =
                child.activate_with(self.surface, self.last_activation_token.as_deref(), intent);
        }
        Ok((child, granted))
    }
    pub(super) fn initial_size(&self) -> (u32, u32) {
        (self.buf_w, self.buf_h)
    }
    pub(super) fn scale_factor(&self) -> f64 {
        self.scale
    }
    pub(super) fn raw_surface_handle(&self) -> Option<RawSurfaceHandle> {
        if self.dpy.is_null() || self.surface.is_null() {
            None
        } else {
            Some(RawSurfaceHandle::Wayland {
                display: self.dpy as usize,
                surface: self.surface as usize,
            })
        }
    }
    fn sync_surface_scale(&mut self) {
        if self.surface.is_null() {
            return;
        }
        let (buf_scale, dst) = surface_scale_plan(
            self.buf_w,
            self.buf_h,
            self.scale,
            !self.viewport.is_null(),
            self.compositor_ver,
        );
        unsafe {
            if let Some(bs) = buf_scale {
                (self.fns.marshal_flags)(self.surface, 8, null(), self.compositor_ver, 0, bs);
            }
            if let Some((lw, lh)) = dst {
                (self.fns.marshal_flags)(self.viewport, 2, null(), 1, 0, lw, lh);
            }
        }
    }
    /// Applies all staged pre-buffer Wayland surface state (`set_buffer_scale`,
    /// `wp_viewport.set_destination`, and opaque/blur regions) for `(buf_w, buf_h)` WITHOUT
    /// issuing `wl_surface.commit()` so either CPU SHM attach+commit or Vulkan `vkQueuePresentKHR`
    /// latches everything atomically with the matching buffer.
    fn apply_pending_surface_state(&mut self, buf_w: u32, buf_h: u32) {
        let (w, h) = (buf_w.max(1), buf_h.max(1));
        if w != self.buf_w || h != self.buf_h {
            self.buf_w = w;
            self.buf_h = h;
            self.pending_surface_geometry = true;
        }
        if self.pending_backdrop {
            self.apply_backdrop(self.granted_backdrop);
            self.pending_backdrop = false;
        }
        if self.pending_surface_geometry {
            self.sync_surface_scale();
            self.sync_backdrop_region();
            self.pending_surface_geometry = false;
        }
    }
    pub(super) fn prepare_gpu_present(&mut self, phys_w: u32, phys_h: u32) {
        if self.disconnected || self.destroyed || self.surface.is_null() {
            return;
        }
        self.apply_pending_surface_state(phys_w, phys_h);
        self.flush_track();
    }
    pub(super) fn set_scale(&mut self, scale: f64) {
        let eff = if !self.input.is_null() {
            let st = unsafe { &mut *self.input };
            st.pending_preferred_scale = None;
            st.scale_state.set_manual_scale(scale)
        } else if scale.is_finite() && scale > 0.0 {
            Some(scale.clamp(0.25, 8.0))
        } else {
            None
        };
        if let Some(eff) = eff {
            self.scale = eff;
            if !self.xdg_state.is_null() {
                unsafe {
                    (*self.xdg_state).scale = eff;
                }
            }
            if !self.input.is_null() {
                let (lw, lh) = wayland_surface_logical_extent(self.buf_w, self.buf_h, eff);
                unsafe {
                    (*self.input).logical_size = (lw as f32, lh as f32);
                }
            }
            self.pending_surface_geometry = true;
        }
    }
    pub(super) fn set_host_scale_override(&mut self, scale: Option<f64>) {
        let eff = if !self.input.is_null() {
            let st = unsafe { &mut *self.input };
            st.pending_preferred_scale = None;
            st.scale_state.set_host_override(scale)
        } else {
            ScaleState::new(self.scale).set_host_override(scale)
        };
        self.scale = eff;
        if !self.xdg_state.is_null() {
            unsafe {
                (*self.xdg_state).scale = eff;
            }
        }
        if !self.input.is_null() {
            let (lw, lh) = wayland_surface_logical_extent(self.buf_w, self.buf_h, eff);
            unsafe {
                (*self.input).logical_size = (lw as f32, lh as f32);
            }
        }
        self.pending_surface_geometry = true;
    }
    pub(super) fn wake_fd(&self) -> Arc<WakeFd> {
        Arc::clone(&self.wake)
    }

    /// Reads the OS clipboard via `wl_data_device` selection offer (`wl_data_offer::receive`),
    /// or directly from our live `wl_data_source` when this window owns the selection.
    pub(super) fn clipboard_get(&self) -> Option<String> {
        if self.input.is_null() || self.disconnected {
            return None;
        }
        let st = unsafe { &*self.input };
        // If we own the active selection source (not cancelled), serve locally to avoid self-deadlock.
        if let Some(own) = st.clipboard_sources.iter().rev().find_map(|&p| {
            (!p.is_null())
                .then(|| unsafe { &*p })
                .and_then(WlClipboardSource::text)
        }) {
            return Some(own);
        }
        let (offer, mime) = st.drops.clipboard_offer_and_mime()?;
        let (rx, tx) = UnixStream::pair().ok()?;
        unsafe {
            // wl_data_offer::receive (opcode 1) transfers dup'd write-end fd to the selection owner.
            (self.fns.marshal_flags)(
                offer,
                1,
                null(),
                st.drops.version,
                0,
                mime.as_ptr(),
                tx.as_raw_fd(),
            );
            let _ = (self.fns.flush)(self.dpy);
        }
        drop(tx);
        read_clipboard_pipe(rx, Duration::from_millis(120))
    }

    /// Publishes `text` to the Wayland OS clipboard via `wl_data_device_manager::create_data_source`
    /// and `wl_data_device::set_selection`.
    pub(super) fn clipboard_set(&mut self, text: &str) -> bool {
        if self.data_manager.is_null() || self.input.is_null() || self.disconnected {
            return false;
        }
        let (device, ver, serial) = unsafe {
            let st = &mut *self.input;
            sweep_clipboard_sources(&mut st.clipboard_sources, self.fns.marshal_flags, false);
            (st.drops.device, st.drops.version, st.last_serial)
        };
        if device.is_null() {
            return false;
        }
        let mf = self.fns.marshal_flags;
        let source = unsafe {
            mf(
                self.data_manager,
                0,
                protocol_interface::<WlDataSource>(),
                ver,
                0,
                null::<c_void>(),
            )
        };
        if source.is_null() {
            return false;
        }
        self.assign_queue(source);
        let state_ptr = Box::into_raw(Box::new(WlClipboardSource::new(source, ver, text)));
        unsafe {
            (self.fns.proxy_add_listener)(source, clipboard_source_listener(), state_ptr.cast());
            for mime in CLIPBOARD_MIMES {
                mf(source, 0, null(), ver, 0, mime.as_ptr()); // wl_data_source::offer
            }
            let st = &mut *self.input;
            for &old in &st.clipboard_sources {
                if !old.is_null() {
                    (*old).on_cancelled();
                }
            }
            st.clipboard_sources.push(state_ptr);
            mf(device, 1, null(), ver, 0, source, serial); // wl_data_device::set_selection
        }
        self.flush_track();
        true
    }

    fn alloc_slot(&mut self, idx: usize, w: u32, h: u32) -> Result<(), WindowError> {
        if self.shm.is_null() {
            return Err(WindowError::PresentFailed);
        }
        let mf = self.fns.marshal_flags;
        self.slots[idx].destroy(mf);
        if self.slots[idx].release.is_null() {
            self.slots[idx].release = Box::into_raw(Box::new(ShmSlotRelease {
                busy: AtomicBool::new(false),
                backpressure_waiting: Arc::clone(&self.shm_backpressure_waiting),
                redraw_ready: Arc::clone(&self.shm_redraw_ready),
                wake: Arc::clone(&self.wake),
            }));
        }
        let stride = w.checked_mul(4).ok_or(WindowError::InvalidDimensions)?;
        let size = (stride as usize)
            .checked_mul(h as usize)
            .ok_or(WindowError::InvalidDimensions)?;
        let (size_i32, w_i32, h_i32, stride_i32) = (
            i32::try_from(size).map_err(|_| WindowError::InvalidDimensions)?,
            i32::try_from(w).map_err(|_| WindowError::InvalidDimensions)?,
            i32::try_from(h).map_err(|_| WindowError::InvalidDimensions)?,
            i32::try_from(stride).map_err(|_| WindowError::InvalidDimensions)?,
        );
        let fd = create_shm_fd(size)?;
        let ptr = unsafe { mmap(null_mut(), size, 3, 1, fd, 0) };
        if ptr.is_null() || ptr == (-1isize) as Ptr {
            unsafe { close(fd) };
            return Err(WindowError::WindowCreateFailed);
        }
        self.slots[idx].fd = fd;
        self.slots[idx].ptr = ptr;
        self.slots[idx].size = size;
        let pool = unsafe {
            mf(
                self.shm,
                0,
                self.fns.shm_pool_iface,
                1,
                0,
                null::<c_void>(),
                fd,
                size_i32,
            )
        };
        if pool.is_null() {
            self.slots[idx].destroy(mf);
            return Err(WindowError::WindowCreateFailed);
        }
        if !self.queue.is_null()
            && let Some(psq) = self.fns.proxy_set_queue
        {
            unsafe { psq(pool, self.queue) };
        }
        self.slots[idx].pool = pool;
        let buffer = unsafe {
            mf(
                pool,
                0,
                self.fns.buffer_iface,
                1,
                0,
                null::<c_void>(),
                0i32,
                w_i32,
                h_i32,
                stride_i32,
                WL_SHM_FORMAT_ARGB8888,
            )
        };
        if buffer.is_null() {
            self.slots[idx].destroy(mf);
            return Err(WindowError::WindowCreateFailed);
        }
        if !self.queue.is_null()
            && let Some(psq) = self.fns.proxy_set_queue
        {
            unsafe { psq(buffer, self.queue) };
        }
        unsafe {
            (self.fns.proxy_add_listener)(
                buffer,
                (&WL_BUFFER_LISTENER as *const WlBufferListener).cast(),
                self.slots[idx].release.cast(),
            )
        };
        self.slots[idx].buffer = buffer;
        self.slots[idx].w = w;
        self.slots[idx].h = h;
        self.slots[idx].set_busy(false);
        Ok(())
    }

    pub(super) fn clamp_repeat_timeout(&self, timeout_ms: Option<u32>) -> Option<u32> {
        if self.input.is_null() {
            return timeout_ms;
        }
        let rep = unsafe { (*self.input).repeat.time_until_next_ms(Instant::now()) };
        match (timeout_ms, rep) {
            (Some(t), Some(r)) => Some(t.min(r)),
            (None, Some(r)) => Some(r),
            (t, None) => t,
        }
    }

    fn dispatch_with_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        if self.close_pending {
            return true;
        }
        if self.disconnected {
            return false;
        }
        unsafe {
            if (!self.frame_cb.is_null() && (*self.frame_cb).frame_ready)
                || self.shm_redraw_ready.load(Ordering::Acquire)
            {
                return true;
            }
            if !self.input.is_null() {
                let st = &*self.input;
                if !st.events.is_empty()
                    || !st.drops.events.is_empty()
                    || !st.ime.events.is_empty()
                    || st.repeat.time_until_next_ms(Instant::now()) == Some(0)
                {
                    return true;
                }
            }
            let (prepare, prepare_queue) = (self.fns.prepare_read, self.fns.prepare_read_queue);
            let (dispatch, dispatch_queue) =
                (self.fns.dispatch_pending, self.fns.dispatch_queue_pending);
            let prep = |d: Ptr, q: Ptr| -> c_int {
                if !q.is_null()
                    && let Some(prq) = prepare_queue
                {
                    prq(d, q)
                } else {
                    prepare(d)
                }
            };
            let disp = |d: Ptr, q: Ptr| -> c_int {
                if !q.is_null()
                    && let Some(dqp) = dispatch_queue
                {
                    dqp(d, q)
                } else {
                    dispatch(d)
                }
            };
            let mut dispatched = false;
            while prep(self.dpy, self.queue) != 0 {
                let n = disp(self.dpy, self.queue);
                if n < 0 {
                    return false;
                }
                if n > 0 {
                    dispatched = true;
                }
            }
            if dispatched
                || (!self.frame_cb.is_null() && (*self.frame_cb).frame_ready)
                || (!self.input.is_null()
                    && (!(*self.input).events.is_empty()
                        || !(*self.input).drops.events.is_empty()
                        || !(*self.input).ime.events.is_empty()))
            {
                (self.fns.cancel_read)(self.dpy);
                return true;
            }
            self.flush_track();
            let fd = (self.fns.get_fd)(self.dpy);
            let event_fd = self.event_fd().unwrap_or(fd);
            let eff_timeout = self.clamp_repeat_timeout(timeout_ms);
            let (ready, wake_ready, mut wl_disc) = poll_two_fds(event_fd, &self.wake, eff_timeout);
            let mut wl_ready = ready;
            if event_fd != fd && ready {
                let mut socket = PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                poll(&mut socket, 1, 0);
                wl_ready = socket.revents & POLLIN != 0;
                wl_disc = socket.revents & (POLLHUP | POLLERR) != 0;
            }
            if wl_disc {
                (self.fns.cancel_read)(self.dpy);
                self.disconnected = true;
                self.close_pending = true;
                return true;
            }
            if wl_ready {
                let read_ok = (self.fns.read_events)(self.dpy) == 0;
                let disp_ok = disp(self.dpy, self.queue) >= 0;
                (read_ok && disp_ok) || wake_ready
            } else {
                (self.fns.cancel_read)(self.dpy);
                let rep_due = !self.input.is_null()
                    && (*self.input).repeat.time_until_next_ms(Instant::now()) == Some(0);
                ready || wake_ready || rep_due
            }
        }
    }

    pub(super) fn has_pending_events(&mut self) -> bool {
        if self.close_pending {
            return true;
        }
        if !self.xdg_state.is_null() {
            // SAFETY: `self.xdg_state` is a valid Box-owned pointer alive for `self`.
            let st = unsafe { &*self.xdg_state };
            if st.close_pending || st.pending_resize.is_some() {
                return true;
            }
        }
        // SAFETY: `self.frame_cb` is a valid Box-owned pointer alive for `self` when non-null.
        if (!self.frame_cb.is_null() && unsafe { (*self.frame_cb).frame_ready })
            || self.shm_redraw_ready.load(Ordering::Acquire)
        {
            return true;
        }
        if !self.input.is_null() {
            // SAFETY: `self.input` is a valid Box-owned pointer alive for `self`.
            let st = unsafe { &*self.input };
            if !st.events.is_empty()
                || !st.drops.events.is_empty()
                || !st.ime.events.is_empty()
                || st.repeat.time_until_next_ms(Instant::now()) == Some(0)
            {
                return true;
            }
        }
        if self.disconnected {
            return false;
        }
        self.flush_track();
        // Dispatch any events already buffered in libwayland's userspace queue without blocking.
        // SAFETY: `self.dpy` (and `self.queue`, if non-null) are live while `!self.disconnected`.
        let dispatched = unsafe {
            if !self.queue.is_null()
                && let Some(dqp) = self.fns.dispatch_queue_pending
            {
                dqp(self.dpy, self.queue)
            } else {
                (self.fns.dispatch_pending)(self.dpy)
            }
        };
        dispatched > 0
    }

    pub(super) fn wait_many_timeout_detailed(
        &mut self,
        extra_fds: &[c_int],
        timeout_ms: Option<u32>,
    ) -> super::WaitWake {
        if self.has_pending_events() {
            return super::WaitWake::Primary;
        }
        let primary_fd = (!self.disconnected).then(|| self.event_fd()).flatten();
        let eff_timeout = self.clamp_repeat_timeout(timeout_ms);
        let wake = poll_many_fds_detailed(primary_fd, extra_fds, &self.wake, eff_timeout);
        if !wake.woke()
            && !self.input.is_null()
            // SAFETY: `self.input` is a valid Box-owned pointer alive for `self`.
            && unsafe { (*self.input).repeat.time_until_next_ms(Instant::now()) == Some(0) }
        {
            return super::WaitWake::Primary;
        }
        wake
    }

    pub(super) fn wait_events_timeout(&mut self, timeout_ms: Option<u32>) -> bool {
        self.dispatch_with_timeout(timeout_ms)
    }
    pub(super) fn sync_configured_size(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if w != self.buf_w || h != self.buf_h {
            self.resize(w, h);
        }
    }
    pub(super) fn poll_events(&mut self, out: &mut Vec<NativeEvent>) {
        let ev_start = out.len();
        // Drain WakeFd so level-triggered `drops.epoll` (`event_fd()`) clears after waking
        // embedded hosts (CLAP `posix_fd_support` / VST3 `IRunLoop`).
        let _ = self.wake.drain();
        if !self.disconnected {
            let _ = self.dispatch_with_timeout(Some(0));
            self.sweep_removed_globals();
            self.flush_track();
        }
        if !self.frame_cb.is_null() {
            unsafe {
                (*self.frame_cb).frame_ready = false;
            }
        }
        if self.shm_redraw_ready.swap(false, Ordering::AcqRel) {
            NativeInputQueue::push_coalesced(out, NativeEvent::Expose);
        }
        if !self.xdg_state.is_null() {
            let st = unsafe { &mut *self.xdg_state };
            if self.readiness.on_configure(st.configured) {
                NativeInputQueue::push_coalesced(out, NativeEvent::Expose);
            }
            if let Some((w, h)) = st.pending_resize.take() {
                NativeInputQueue::push_coalesced(out, NativeEvent::Resize(w, h));
            }
            if st.close_pending {
                st.close_pending = false;
                NativeInputQueue::push_coalesced(out, NativeEvent::CloseRequested);
            }
        }
        if self.close_pending {
            self.close_pending = false;
            NativeInputQueue::push_coalesced(out, NativeEvent::CloseRequested);
        }
        if self.sweep_outbound_sources(false) && !self.disconnected {
            self.flush_track();
        }
        if !self.input.is_null() {
            let st = unsafe { &mut *self.input };
            sweep_clipboard_sources(&mut st.clipboard_sources, self.fns.marshal_flags, false);
            st.drops.drain(self.fns.marshal_flags);
            st.drops.flush_into(&mut st.events);
            st.ime.flush_into(&mut st.events);
            let _ = st
                .repeat
                .fire_due_gated(Instant::now(), st.mods, &mut st.keys, &mut st.events);
            let mut pref = st.pending_preferred_scale.take();
            let has_override = st.scale_state.has_host_override();
            if !self.xdg_state.is_null()
                && let Some(out_scale) = unsafe { (*self.xdg_state).outputs.take_scale_dirty() }
                && !st.received_fractional_scale
                && pref.is_none()
                && let Some(eff) = st.scale_state.on_os_scale(f64::from(out_scale), 1e-4)
            {
                pref = Some(eff);
            }
            st.events.drain_into(out);
            if !has_override && let Some(eff) = pref {
                self.scale = eff;
                let layer_cfg = if !self.xdg_state.is_null() {
                    let xst = unsafe { &mut *self.xdg_state };
                    xst.scale = eff;
                    xst.layer_configured
                } else {
                    None
                };
                emit_preferred_scale_and_layer_resize(out, ev_start, eff, layer_cfg);
                self.pending_surface_geometry = true;
            }
        }
        if let Some((w, h)) = out[ev_start..].iter().rev().find_map(|e| match *e {
            NativeEvent::Resize(w, h) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        }) {
            self.sync_configured_size(w, h);
        }
    }
    pub(super) fn present_rgba8(&mut self, w: u32, h: u32, rgba: &[u8]) -> Result<(), WindowError> {
        if !self.readiness.can_commit_buffer() {
            if !self.disconnected {
                let _ = self.dispatch_with_timeout(Some(0));
            }
            if !self.xdg_state.is_null() {
                let configured = unsafe { (*self.xdg_state).configured };
                let _ = self.readiness.on_configure(configured);
            }
            if !self.readiness.can_commit_buffer() {
                // Initial xdg/layer configure has not arrived yet; avoid committing an
                // unconfigured buffer (Wayland protocol error) and wake once configure arrives.
                self.last_cpu_present_deferred = true;
                self.flush_track();
                return Ok(());
            }
        }
        let slot_states = |slots: &[ShmSlot; MAX_SHM_SLOTS]| {
            std::array::from_fn::<(bool, bool), MAX_SHM_SLOTS, _>(|i| {
                (slots[i].is_allocated(), slots[i].is_busy())
            })
        };
        let decision = match select_shm_slot_initial(&slot_states(&self.slots), self.next_slot) {
            ShmSlotDecision::DispatchThenRetry => {
                let _ = self.dispatch_with_timeout(Some(0));
                select_shm_slot_after_dispatch(&slot_states(&self.slots), self.next_slot)
            }
            other => other,
        };
        let idx = match decision {
            ShmSlotDecision::Use(idx) => {
                self.shm_backpressure_waiting
                    .store(false, Ordering::Release);
                idx
            }
            ShmSlotDecision::SkipBackpressure | ShmSlotDecision::DispatchThenRetry => {
                // Compositor is holding all 3 slots; arm a redraw on the next `wl_buffer::release`
                // and skip this frame gracefully instead of tripping fatal CPU present failure.
                self.last_cpu_present_deferred = true;
                self.shm_backpressure_waiting.store(true, Ordering::Release);
                let _ = self.arm_frame_callback();
                self.flush_track();
                return Ok(());
            }
        };
        if self.slots[idx].w != w
            || self.slots[idx].h != h
            || self.slots[idx].ptr.is_null()
            || self.slots[idx].buffer.is_null()
        {
            self.alloc_slot(idx, w, h)
                .map_err(|_| WindowError::PresentFailed)?;
        }
        rgba_to_bgra(rgba, &mut self.bgra);
        if self.bgra.len() > self.slots[idx].size {
            return Err(WindowError::PresentFailed);
        }
        let buf = self.slots[idx].buffer;
        let dst = self.slots[idx].ptr.cast::<u8>();
        self.slots[idx].set_busy(true);
        self.apply_pending_surface_state(w, h);
        unsafe {
            std::ptr::copy_nonoverlapping(self.bgra.as_ptr(), dst, self.bgra.len());
            (self.fns.marshal_flags)(
                self.surface,
                1,
                null(),
                self.compositor_ver,
                0,
                buf,
                0i32,
                0i32,
            );
            let damage_op = if self.compositor_ver >= 4 { 9 } else { 2 };
            (self.fns.marshal_flags)(
                self.surface,
                damage_op,
                null(),
                self.compositor_ver,
                0,
                0i32,
                0i32,
                w as i32,
                h as i32,
            );
        }
        let _ = self.arm_frame_callback();
        unsafe {
            (self.fns.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
        }
        let flush_rc = self.flush_track();
        if flush_rc < 0 && !self.wants_write {
            self.disconnected = true;
            return Err(WindowError::PresentFailed);
        }
        self.last_cpu_present_deferred = false;
        self.last_presented_slot = Some(idx);
        self.next_slot = (idx + 1) % MAX_SHM_SLOTS;
        Ok(())
    }
    pub(super) fn cpu_present_deferred(&self) -> bool {
        self.last_cpu_present_deferred || self.shm_backpressure_waiting.load(Ordering::Acquire)
    }

    /// Commits a valid `wl_shm` backing buffer + geometry on an outer standalone `xdg_toplevel`
    /// `wl_surface` that hosts a desync child `wl_subsurface` (`MORF#539`).
    ///
    /// Per `xdg-shell`, a toplevel window (strictly enforced by KWin 6.8) is never mapped until
    /// a non-null buffer is attached and committed on the toplevel `wl_surface` itself; a buffer
    /// on a child `wl_subsurface` alone does not map an unmapped parent. When `wp_viewporter` is
    /// present, reuses a 1x1 opaque `wl_shm` buffer scaled via `wp_viewport.set_destination(lw, lh)`
    /// so resizing allocates zero per-frame buffers.
    pub(super) fn commit_standalone_host_surface(
        &mut self,
        logical_w: u32,
        logical_h: u32,
    ) -> bool {
        if self.disconnected
            || self.destroyed
            || self.surface.is_null()
            || self.xdg_surface.is_null()
            || self.xdg_toplevel.is_null()
            || !self.readiness.can_commit_buffer()
        {
            return false;
        }
        let lw = logical_w.max(1);
        let lh = logical_h.max(1);
        let cur_seq = if self.xdg_state.is_null() {
            0
        } else {
            // SAFETY: `self.xdg_state` is a live boxed allocation owned by `self`.
            unsafe { (*self.xdg_state).configure_seq }
        };
        if self.host_backdrop_size == Some((lw, lh)) && self.host_backdrop_seq == cur_seq {
            return false;
        }
        let use_viewport = !self.viewport.is_null();
        let (buf_w, buf_h) = if use_viewport { (1, 1) } else { (lw, lh) };
        if self.slots[0].w != buf_w
            || self.slots[0].h != buf_h
            || self.slots[0].ptr.is_null()
            || self.slots[0].buffer.is_null()
        {
            if self.alloc_slot(0, buf_w, buf_h).is_err() {
                return false;
            }
            // Opaque dark neutral backing pixel (ARGB8888 little-endian BGRA: 0x18, 0x14, 0x14, 0xFF).
            let pixel: [u8; 4] = [0x18, 0x14, 0x14, 0xFF];
            let byte_len = (buf_w as usize)
                .saturating_mul(buf_h as usize)
                .saturating_mul(4);
            if byte_len <= self.slots[0].size {
                // SAFETY: `slots[0].ptr` is an mmap'd SHM region of `slots[0].size` bytes.
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(self.slots[0].ptr.cast::<u8>(), byte_len)
                };
                for chunk in dst.as_chunks_mut::<4>().0 {
                    *chunk = pixel;
                }
            }
        }
        let buf = self.slots[0].buffer;
        if buf.is_null() {
            return false;
        }
        self.commit_standalone_host_surface_with_buffer(buf, buf_w, buf_h, lw, lh, use_viewport);
        self.host_backdrop_size = Some((lw, lh));
        self.host_backdrop_seq = cur_seq;
        true
    }

    fn commit_standalone_host_surface_with_buffer(
        &mut self,
        buf: Ptr,
        buf_w: u32,
        buf_h: u32,
        lw: u32,
        lh: u32,
        use_viewport: bool,
    ) {
        let mf = self.fns.marshal_flags;
        // SAFETY: proxies (`surface`, `xdg_surface`, optional `viewport`, `buf`) are live Wayland
        // objects on this window's display connection.
        unsafe {
            if self.compositor_ver >= 3 {
                mf(self.surface, 8, null(), self.compositor_ver, 0, 1i32); // set_buffer_scale(1)
            }
            if use_viewport {
                mf(self.viewport, 2, null(), 1, 0, lw as i32, lh as i32); // wp_viewport::set_destination
            }
            // xdg_surface::set_window_geometry(x=0, y=0, width=lw, height=lh) (opcode 3).
            mf(
                self.xdg_surface,
                3,
                null(),
                1,
                0,
                0i32,
                0i32,
                lw as i32,
                lh as i32,
            );
            // wl_surface::attach(buf, 0, 0) (opcode 1).
            mf(
                self.surface,
                1,
                null(),
                self.compositor_ver,
                0,
                buf,
                0i32,
                0i32,
            );
            // wl_surface::damage_buffer (opcode 9, ver >= 4) or wl_surface::damage (opcode 2).
            let (damage_op, dw, dh) = if self.compositor_ver >= 4 {
                (9u32, buf_w as i32, buf_h as i32)
            } else {
                (2u32, lw as i32, lh as i32)
            };
            mf(
                self.surface,
                damage_op,
                null(),
                self.compositor_ver,
                0,
                0i32,
                0i32,
                dw,
                dh,
            );
            // wl_surface::commit (opcode 6).
            mf(self.surface, 6, null(), self.compositor_ver, 0);
        }
        if !self.dpy.is_null() {
            self.flush_track();
        }
    }
    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if w != self.buf_w || h != self.buf_h {
            self.buf_w = w;
            self.buf_h = h;
            if !self.input.is_null() {
                let (lw, lh) = wayland_surface_logical_extent(w, h, self.scale);
                unsafe {
                    (*self.input).logical_size = (lw as f32, lh as f32);
                }
            }
            self.pending_surface_geometry = true;
        }
    }
    pub(super) fn is_dock_reserved(&self) -> bool {
        self.dock_reserved
    }
    pub(super) fn dock_edge(&self) -> Option<crate::shell::DockEdge> {
        effective_wayland_dock_edge(self.dock_reserved, self.dock_options.as_ref())
    }
    pub(super) fn set_dock_thickness(&mut self, thickness_px: u32) -> Option<(u32, u32)> {
        let opts = self.dock_options.as_mut()?;
        opts.thickness_px = super::dock::clamp_dock_thickness(thickness_px);
        if !self.layer_surface.is_null() {
            let (_, lw, lh, zone) = super::dock::wayland_layer_spec(opts.edge, opts.thickness_px);
            unsafe {
                (self.fns.marshal_flags)(
                    self.layer_surface,
                    0,
                    null(),
                    self.layer_shell_ver,
                    0,
                    lw,
                    lh,
                );
                (self.fns.marshal_flags)(
                    self.layer_surface,
                    2,
                    null(),
                    self.layer_shell_ver,
                    0,
                    zone,
                );
                (self.fns.marshal_flags)(self.surface, 6, null(), self.compositor_ver, 0);
            }
            self.flush_track();
            None
        } else {
            let (nw, nh) = fallback_dock_surface_size(
                opts.edge,
                opts.thickness_px,
                self.scale,
                (self.buf_w, self.buf_h),
            );
            self.resize(nw, nh);
            if !self.xdg_state.is_null() {
                unsafe { (*self.xdg_state).pending_resize = Some((nw, nh)) };
            }
            self.wake.wake();
            Some((nw, nh))
        }
    }

    pub(super) fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        let _ = self.sweep_outbound_sources(true);
        let mf = self.fns.marshal_flags;
        for slot in &mut self.slots {
            slot.destroy(mf);
            if !slot.release.is_null() {
                unsafe {
                    drop(Box::from_raw(slot.release));
                }
                slot.release = null_mut();
            }
        }
        unsafe {
            if !self.registry.is_null() {
                (self.fns.proxy_destroy)(self.registry);
                self.registry = null_mut();
            }
            if !self.reg_state.is_null() {
                let reg = Box::from_raw(self.reg_state);
                for entry_ptr in reg.added_outputs {
                    let entry = Box::from_raw(entry_ptr);
                    if !entry.xdg_output.is_null() {
                        mf(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                    }
                    if !entry.proxy.is_null() {
                        if entry.ver >= 3 {
                            mf(entry.proxy, 0, null(), entry.ver, WL_MARSHAL_FLAG_DESTROY);
                        } else {
                            (self.fns.proxy_destroy)(entry.proxy);
                        }
                    }
                }
                self.reg_state = null_mut();
            }
            if !self.input.is_null() {
                let st = &mut *self.input;
                sweep_clipboard_sources(&mut st.clipboard_sources, mf, true);
                if !st.text_input.is_null() {
                    mf(st.text_input, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                    st.text_input = null_mut();
                }
                st.drops.destroy(mf, self.fns.proxy_destroy);
                st.cursor.destroy(mf);
                for proxy in [st.pointer, st.keyboard, st.touch] {
                    if !proxy.is_null() {
                        if st.seat_ver >= 3 {
                            mf(
                                proxy,
                                if proxy == st.pointer { 1 } else { 0 },
                                null(),
                                st.seat_ver,
                                WL_MARSHAL_FLAG_DESTROY,
                            );
                        } else {
                            (self.fns.proxy_destroy)(proxy);
                        }
                    }
                }
            }
            if !self.text_input_mgr.is_null() {
                mf(self.text_input_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.text_input_mgr = null_mut();
            }
            if !self.cursor_manager.is_null() {
                mf(self.cursor_manager, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.cursor_manager = null_mut();
            }
            if !self.data_manager.is_null() {
                (self.fns.proxy_destroy)(self.data_manager);
                self.data_manager = null_mut();
            }
            if !self.seat.is_null() {
                (self.fns.proxy_destroy)(self.seat);
                self.seat = null_mut();
            }
            if !self.layer_surface.is_null() {
                mf(
                    self.layer_surface,
                    7,
                    null(),
                    self.layer_shell_ver.max(1),
                    WL_MARSHAL_FLAG_DESTROY,
                );
                self.layer_surface = null_mut();
            }
            if !self.layer_shell.is_null() {
                if self.layer_shell_ver >= 3 {
                    mf(
                        self.layer_shell,
                        1,
                        null(),
                        self.layer_shell_ver,
                        WL_MARSHAL_FLAG_DESTROY,
                    );
                } else {
                    (self.fns.proxy_destroy)(self.layer_shell);
                }
                self.layer_shell = null_mut();
            }
            for entry_ptr in self.outputs.drain(..) {
                let entry = Box::from_raw(entry_ptr);
                if !entry.xdg_output.is_null() {
                    mf(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                }
                if !entry.proxy.is_null() {
                    if entry.ver >= 3 {
                        mf(entry.proxy, 0, null(), entry.ver, WL_MARSHAL_FLAG_DESTROY);
                    } else {
                        (self.fns.proxy_destroy)(entry.proxy);
                    }
                }
            }
            if !self.xdg_output_mgr.is_null() {
                mf(self.xdg_output_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_output_mgr = null_mut();
            }
            if !self.ext_bg_surf.is_null() {
                mf(self.ext_bg_surf, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.ext_bg_surf = null_mut();
            }
            if !self.ext_bg_mgr.is_null() {
                mf(self.ext_bg_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.ext_bg_mgr = null_mut();
            }
            if !self.kde_blur.is_null() {
                mf(self.kde_blur, 2, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.kde_blur = null_mut();
            }
            if !self.kde_blur_mgr.is_null() {
                (self.fns.proxy_destroy)(self.kde_blur_mgr);
                self.kde_blur_mgr = null_mut();
            }
            if !self.zxdg_imported.is_null() {
                mf(self.zxdg_imported, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.zxdg_imported = null_mut();
            }
            if !self.zxdg_importer.is_null() {
                mf(self.zxdg_importer, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.zxdg_importer = null_mut();
            }
            if !self.xdg_activation.is_null() {
                mf(self.xdg_activation, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_activation = null_mut();
            }
            if !self.clap_embedded.is_null() {
                mf(self.clap_embedded, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.clap_embedded = null_mut();
            }
            if !self.clap_embed.is_null() {
                mf(self.clap_embed, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.clap_embed = null_mut();
            }
            // Destroy `zxdg_toplevel_decoration_v1` BEFORE `xdg_toplevel` (avoids `orphaned` error).
            if !self.xdg_decoration.is_null() {
                mf(self.xdg_decoration, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_decoration = null_mut();
            }
            if !self.xdg_decoration_mgr.is_null() {
                mf(
                    self.xdg_decoration_mgr,
                    0,
                    null(),
                    1,
                    WL_MARSHAL_FLAG_DESTROY,
                );
                self.xdg_decoration_mgr = null_mut();
            }
            if !self.xdg_toplevel.is_null() {
                mf(self.xdg_toplevel, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_toplevel = null_mut();
            }
            if !self.xdg_surface.is_null() {
                mf(self.xdg_surface, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_surface = null_mut();
            }
            if !self.xdg_wm_base.is_null() {
                mf(self.xdg_wm_base, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.xdg_wm_base = null_mut();
            }
            if !self.frac_scale.is_null() {
                mf(self.frac_scale, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.frac_scale = null_mut();
            }
            if !self.viewport.is_null() {
                mf(self.viewport, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.viewport = null_mut();
            }
            if !self.frac_mgr.is_null() {
                mf(self.frac_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.frac_mgr = null_mut();
            }
            if !self.viewporter.is_null() {
                mf(self.viewporter, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.viewporter = null_mut();
            }
            if !self.frame_cb.is_null() {
                let mut cb = Box::from_raw(self.frame_cb);
                self.frame_cb = null_mut();
                cb.cleanup();
            }
            // Destroy `subsurface` and `surface` BEFORE freeing `xdg_state` / `input` because
            // `wl_surface` carries `WL_SURFACE_LISTENER` pointing at `xdg_state`.
            if !self.subsurface.is_null() {
                mf(self.subsurface, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.subsurface = null_mut();
            }
            if !self.surface.is_null() {
                mf(
                    self.surface,
                    0,
                    null(),
                    self.compositor_ver,
                    WL_MARSHAL_FLAG_DESTROY,
                );
                self.surface = null_mut();
            }
            if !self.xdg_state.is_null() {
                drop(Box::from_raw(self.xdg_state));
                self.xdg_state = null_mut();
            }
            if !self.input.is_null() {
                drop(Box::from_raw(self.input));
                self.input = null_mut();
            }
            self.fallback_epoll = None;
            if !self.subcompositor.is_null() {
                mf(self.subcompositor, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                self.subcompositor = null_mut();
            }
            if !self.shm.is_null() {
                (self.fns.proxy_destroy)(self.shm);
                self.shm = null_mut();
            }
            if !self.compositor.is_null() {
                (self.fns.proxy_destroy)(self.compositor);
                self.compositor = null_mut();
            }
            if !self.queue.is_null()
                && let Some(qd) = self.fns.queue_destroy
            {
                qd(self.queue);
                self.queue = null_mut();
            }
            if !self.dpy.is_null() {
                if self.owns_display {
                    (self.fns.disconnect)(self.dpy);
                } else {
                    let _ = (self.fns.flush)(self.dpy);
                }
                self.dpy = null_mut();
            }
            if !self.lib.is_null() {
                dlclose(self.lib);
                self.lib = null_mut();
            }
        }
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct WlOutputsProbe {
    marshal_flags: WlMarshalFlagsFn,
    output_iface: *const c_void,
    outputs: Vec<(Ptr, u32)>,
    xdg_output_mgr: Ptr,
    xdg_output_mgr_ver: u32,
}

unsafe extern "C" fn wl_probe_global(
    data: Ptr,
    registry: Ptr,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    if data.is_null() || interface.is_null() {
        return;
    }
    let st = unsafe { &mut *data.cast::<WlOutputsProbe>() };
    let iface_bytes = unsafe { CStr::from_ptr(interface) }.to_bytes();
    if iface_bytes == b"wl_output" && !st.output_iface.is_null() {
        let ver = version.clamp(1, 4);
        let iface_name = unsafe { *st.output_iface.cast::<*const c_char>() };
        let op = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                st.output_iface,
                ver,
                0,
                name,
                iface_name,
                ver,
                null::<c_void>(),
            )
        };
        if !op.is_null() {
            st.outputs.push((op, ver));
        }
    } else if iface_bytes == b"zxdg_output_manager_v1"
        && st.xdg_output_mgr.is_null()
        && version >= 2
    {
        let ver = version.clamp(2, 3);
        st.xdg_output_mgr_ver = ver;
        st.xdg_output_mgr = unsafe {
            (st.marshal_flags)(
                registry,
                0,
                protocol_interface::<ZxdgOutputManagerV1>(),
                ver,
                0,
                name,
                c"zxdg_output_manager_v1".as_ptr(),
                ver,
                null::<c_void>(),
            )
        };
    }
}
unsafe extern "C" fn wl_probe_global_remove(_: Ptr, _: Ptr, _: u32) {}
static WL_PROBE_REGISTRY_LISTENER: WlRegistryListener = WlRegistryListener {
    global: wl_probe_global,
    global_remove: wl_probe_global_remove,
};

pub(super) fn dock_outputs() -> Vec<String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Vec::new();
    }
    let lib = unsafe { dlopen(c"libwayland-client.so.0".as_ptr(), 1) };
    if lib.is_null() {
        return Vec::new();
    }
    let Ok(fns) = (unsafe { WaylandFns::load(lib) }) else {
        unsafe { dlclose(lib) };
        return Vec::new();
    };
    if fns.output_iface.is_null() {
        unsafe { dlclose(lib) };
        return Vec::new();
    }
    let dpy = unsafe { (fns.connect)(null()) };
    if dpy.is_null() {
        unsafe { dlclose(lib) };
        return Vec::new();
    }
    let (marshal_flags, proxy_destroy, proxy_add_listener) =
        (fns.marshal_flags, fns.proxy_destroy, fns.proxy_add_listener);
    let mut names = Vec::new();
    unsafe {
        let registry = marshal_flags(dpy, 1, fns.registry_iface, 1, 0, null::<c_void>());
        if !registry.is_null() {
            let mut probe = WlOutputsProbe {
                marshal_flags,
                output_iface: fns.output_iface,
                outputs: Vec::new(),
                xdg_output_mgr: null_mut(),
                xdg_output_mgr_ver: 0,
            };
            proxy_add_listener(
                registry,
                (&WL_PROBE_REGISTRY_LISTENER as *const WlRegistryListener).cast(),
                (&raw mut probe).cast(),
            );
            if bounded_wayland_sync(dpy, null_mut(), &fns, WAYLAND_INIT_SYNC_TIMEOUT_MS)
                && !probe.outputs.is_empty()
            {
                let mut entries: Vec<Box<WlOutputEntry>> = probe
                    .outputs
                    .iter()
                    .enumerate()
                    .map(|(i, &(op, ver))| {
                        Box::new(WlOutputEntry {
                            global_name: i as u32,
                            proxy: op,
                            ver,
                            xdg_output: null_mut(),
                            name: None,
                            refresh_hz: None,
                            xdg_state: null_mut(),
                        })
                    })
                    .collect();
                for entry in &mut entries {
                    let ptr: *mut WlOutputEntry = &raw mut **entry;
                    proxy_add_listener(
                        entry.proxy,
                        (&WL_OUTPUT_LISTENER as *const WlOutputListener).cast(),
                        ptr.cast(),
                    );
                    if entry.ver < 4 && !probe.xdg_output_mgr.is_null() {
                        let xo = marshal_flags(
                            probe.xdg_output_mgr,
                            1,
                            protocol_interface::<ZxdgOutputV1>(),
                            probe.xdg_output_mgr_ver,
                            0,
                            null::<c_void>(),
                            entry.proxy,
                        );
                        if !xo.is_null() {
                            entry.xdg_output = xo;
                            proxy_add_listener(
                                xo,
                                (&ZXDG_OUTPUT_LISTENER as *const ZxdgOutputListener).cast(),
                                ptr.cast(),
                            );
                        }
                    }
                }
                let _ = bounded_wayland_sync(dpy, null_mut(), &fns, WAYLAND_INIT_SYNC_TIMEOUT_MS);
                for entry in &entries {
                    if let Some(n) = entry.name.as_ref().filter(|s| !s.is_empty())
                        && !names.contains(n)
                    {
                        names.push(n.clone());
                    }
                    if !entry.xdg_output.is_null() {
                        marshal_flags(entry.xdg_output, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
                    }
                    if entry.ver >= 3 {
                        marshal_flags(entry.proxy, 0, null(), entry.ver, WL_MARSHAL_FLAG_DESTROY);
                    } else {
                        proxy_destroy(entry.proxy);
                    }
                }
            } else {
                for (op, ver) in probe.outputs {
                    if ver >= 3 {
                        marshal_flags(op, 0, null(), ver, WL_MARSHAL_FLAG_DESTROY);
                    } else {
                        proxy_destroy(op);
                    }
                }
            }
            if !probe.xdg_output_mgr.is_null() {
                marshal_flags(probe.xdg_output_mgr, 0, null(), 1, WL_MARSHAL_FLAG_DESTROY);
            }
            proxy_destroy(registry);
        }
        (fns.disconnect)(dpy);
        dlclose(lib);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_fractional_scale_and_viewport_plan() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        let ptr = std::ptr::from_mut(&mut st).cast::<c_void>();
        let mut evs = Vec::new();
        // Zero scale is ignored.
        unsafe { wp_frac_preferred_scale(ptr, null_mut(), 0) };
        st.events.drain_into(&mut evs);
        assert!(st.pending_preferred_scale.is_none() && evs.is_empty());

        // 180/120 = 1.5x updates ScaleState and emits ScaleChanged(1.5).
        unsafe { wp_frac_preferred_scale(ptr, null_mut(), 180) };
        st.events.drain_into(&mut evs);
        assert_eq!(
            (
                st.pending_preferred_scale.take(),
                st.scale_state.os(),
                st.scale_state.effective(),
                &evs[..]
            ),
            (Some(1.5), 1.5, 1.5, &[NativeEvent::ScaleChanged(1.5)][..])
        );

        // Identical preferred_scale must not emit duplicate ScaleChanged.
        unsafe { wp_frac_preferred_scale(ptr, null_mut(), 180) };
        st.events.drain_into(&mut evs);
        assert!(
            st.pending_preferred_scale.is_none() && evs.len() == 1,
            "identical preferred_scale must not emit duplicate ScaleChanged"
        );

        // Active host_override prevents wp_frac_preferred_scale from clobbering scale or emitting ScaleChanged,
        // while still recording latest os scale.
        assert_eq!(st.scale_state.set_host_override(Some(2.0)), 2.0);
        unsafe { wp_frac_preferred_scale(ptr, null_mut(), 240) }; // 2.0 OS -> then 1.25 OS
        unsafe { wp_frac_preferred_scale(ptr, null_mut(), 150) };
        st.events.drain_into(&mut evs);
        assert_eq!(
            (
                st.pending_preferred_scale,
                st.scale_state.os(),
                st.scale_state.effective(),
                evs.len()
            ),
            (None, 1.25, 2.0, 1),
            "host_override must record os scale without clobbering active scale"
        );

        // Clearing host_override restores the true recorded OS scale (including 2.0x integer output).
        assert_eq!(st.scale_state.set_host_override(None), 1.25);
        st.scale_state = ScaleState::new(2.0); // 2x integer output without fractional-scale protocol
        assert_eq!(st.scale_state.set_host_override(Some(1.5)), 1.5);
        assert_eq!(
            st.scale_state.set_host_override(None),
            2.0,
            "clearing override on 2x integer output must restore 2.0 (not 1.0)"
        );

        assert_eq!(
            surface_scale_plan(900, 600, 1.5, true, 4),
            (Some(1), Some((600, 400)))
        );
        assert_eq!(
            surface_scale_plan(1201, 801, 1.5, true, 4),
            (Some(1), Some((801, 534)))
        );
        assert_eq!(
            surface_scale_plan(900, 600, 1.5, true, 2),
            (None, Some((600, 400)))
        );
        assert_eq!(
            surface_scale_plan(1200, 800, 2.0, false, 4),
            (Some(2), None)
        );
        assert_eq!(surface_scale_plan(1200, 800, 2.0, false, 2), (None, None));
    }

    #[test]
    fn wayland_axis_value120_takes_precedence_over_discrete_and_continuous() {
        assert_eq!(
            resolve_wayland_wheel_delta([0.0, 0.0], [None, None], [None, None]),
            None
        );
        // Quarter detent vertical down (+30 / 120 = +0.25 -> negated to -0.25)
        assert_eq!(
            resolve_wayland_wheel_delta([1.0, 0.0], [Some(1), None], [Some(30), None]),
            Some((0.0, -0.25))
        );
        // Two detents horizontal right (+240 / 120 = +2.0)
        assert_eq!(
            resolve_wayland_wheel_delta([0.0, 0.5], [None, Some(1)], [None, Some(240)]),
            Some((2.0, -0.0))
        );
        // Fallback to discrete steps when value120 is absent
        assert_eq!(
            resolve_wayland_wheel_delta([0.5, 0.0], [Some(-2), None], [None, None]),
            Some((0.0, 2.0))
        );
        // Fallback to continuous axis when neither value120 nor discrete is present
        assert_eq!(
            resolve_wayland_wheel_delta([1.5, -0.5], [None, None], [None, None]),
            Some((-0.5, -1.5))
        );
    }

    #[test]
    fn wayland_press_serial_ignores_release_and_retires_prior_source() {
        use matari_audio_drag_and_drop as dnd;
        struct P(Option<dnd::WaylandReporter>);
        impl dnd::WaylandRuntimePort for &mut P {
            type Error = std::io::Error;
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
        struct A<'a>(&'a mut P);
        impl dnd::ToolkitAdapter for A<'_> {
            type Error = std::io::Error;
            fn outbound_route(&self) -> Option<dnd::SessionRoute> {
                Some(dnd::SessionRoute {
                    protocol: dnd::NativeProtocol::WaylandDataDevice,
                    source: dnd::SourceContext::Wayland,
                })
            }
            fn schedule_outbound(
                &mut self,
                t: dnd::StartTicket,
            ) -> Result<(), dnd::RejectedStart<Self::Error>> {
                t.start_wayland(&mut *self.0).map_err(|e| panic!("{e}"))
            }
            fn drive_inbound(
                &mut self,
                _: &mut dyn dnd::InboundHandler,
            ) -> Result<dnd::InboundDisposition, Self::Error> {
                Ok(dnd::InboundDisposition::Unhandled)
            }
        }
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            std::ptr::null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> std::ffi::c_int {
            0
        }
        let tmp = std::env::temp_dir().join(format!("morf_wl_ser_{}.wav", std::process::id()));
        std::fs::write(&tmp, b"RIFF").unwrap();
        let (mut ctrl, mut p) = (dnd::Controller::new(), P(None));
        ctrl.start_outbound(
            &mut A(&mut p),
            dnd::FileSet::try_from_paths([tmp.clone()]).unwrap(),
        )
        .unwrap();
        let src_ptr = Box::into_raw(Box::new(super::super::dnd_outbound::make_test_source(
            Vec::new(),
            p.0.take().unwrap(),
        )));
        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        st.outbound_sources.push(src_ptr);
        st.record_pointer_button(55, 100, 0);
        assert_eq!(st.last_press_serial, 0, "release must not set press serial");
        assert!(
            !unsafe { (*src_ptr).is_terminal() },
            "release must not retire prior source"
        );
        st.record_pointer_button(77, 110, 1);
        assert_eq!(st.last_press_serial, 77);
        assert!(
            unsafe { (*src_ptr).is_terminal() },
            "new press must retire prior non-terminal source"
        );
        st.record_pointer_button(88, 120, 0);
        assert_eq!(
            st.last_press_serial, 77,
            "subsequent release must never clobber last_press_serial"
        );
        assert!(super::super::dnd_outbound::sweep_outbound_sources(
            &mut st.outbound_sources,
            noop_mf,
            false
        ));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wayland_surface_scale_plan_updates_viewport_destination_on_resize() {
        assert_eq!(
            surface_scale_plan(300, 1620, 1.5, true, 5),
            (Some(1), Some((200, 1080)))
        );
        assert_eq!(
            surface_scale_plan(480, 1620, 1.5, true, 5),
            (Some(1), Some((320, 1080)))
        );
        assert_eq!(
            surface_scale_plan(640, 2160, 2.0, false, 5),
            (Some(2), None)
        );
    }

    #[test]
    fn wayland_blur_region_extent_matches_viewport_plan_and_transitions_cleanly() {
        for &(pw, ph, scale) in &[
            (800, 600, 1.0),
            (900, 600, 1.5),
            (1201, 801, 1.5),
            (1001, 626, 1.25),
            (0, 0, 1.0),
        ] {
            let ext = wayland_surface_logical_extent(pw, ph, scale);
            let (_, vp_dst) = surface_scale_plan(pw, ph, scale, true, 5);
            assert_eq!(
                vp_dst,
                Some(ext),
                "blur region must match wp_viewport dst for ({pw}x{ph} @ {scale}x)"
            );
        }
        assert_eq!(wayland_surface_logical_extent(1201, 801, 1.5), (801, 534));
        assert_eq!(wayland_surface_logical_extent(1001, 626, 1.25), (801, 501));
        assert_eq!(
            wayland_surface_logical_extent(800, 600, f64::NAN),
            (800, 600)
        );
        assert_eq!(wayland_surface_logical_extent(800, 600, -2.0), (800, 600));
        let (big_w, big_h) = wayland_surface_logical_extent(u32::MAX, u32::MAX, 0.25);
        assert!(big_w < i32::MAX / 2 && big_h < i32::MAX / 2);

        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Frosted, 800, 600, 1.0, None),
            Some((800, 600))
        );
        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Frosted, 800, 600, 1.0, Some((800, 600))),
            None
        );
        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Frosted, 1500, 900, 1.0, Some((800, 600))),
            Some((1500, 900))
        );
        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Frosted, 1500, 900, 1.5, Some((1500, 900))),
            Some((1000, 600))
        );
        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Translucent, 1500, 900, 1.5, None),
            None
        );
        assert_eq!(
            plan_backdrop_region(crate::Backdrop::Opaque, 1500, 900, 1.5, None),
            Some((1000, 600))
        );
    }

    #[test]
    fn wayland_epoll_wakes_on_wake_fd_and_drains_cleanly() {
        use std::io::{Read, Write};
        use std::mem::MaybeUninit;
        let (mut rx, mut tx) = UnixStream::pair().expect("unix stream pair");
        let wake = WakeFd::new();
        let ep = create_event_epoll(rx.as_raw_fd(), wake.raw()).expect("epoll create");
        let wait_once = || -> Vec<u64> {
            let mut buf = [MaybeUninit::<epoll::Event>::uninit(); 4];
            let (events, _) = epoll::wait(
                &ep,
                &mut buf,
                Some(&rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                }),
            )
            .expect("epoll wait");
            events.iter().map(|e| e.data.u64()).collect()
        };

        assert!(wait_once().is_empty(), "idle epoll must have no ready fds");

        // Audio/parameter thread wake triggers EventData(1) immediately.
        wake.wake();
        assert_eq!(
            wait_once(),
            vec![1],
            "WakeFd must trigger embedded epoll EPOLLIN"
        );

        // Draining WakeFd clears level-triggered readability (no host spin loop).
        assert_eq!(wake.drain(), 1);
        assert!(
            wait_once().is_empty(),
            "drained WakeFd must not keep epoll readable"
        );

        // Compositor socket traffic triggers EventData(0).
        tx.write_all(&[1u8]).expect("write");
        assert_eq!(
            wait_once(),
            vec![0],
            "Wayland socket must trigger EventData(0)"
        );
        let mut byte = [0u8; 1];
        rx.read_exact(&mut byte).expect("read");
        assert!(wait_once().is_empty());
    }

    #[test]
    fn wayland_frame_callback_lifecycle_tracks_done_and_cleans_pending_on_destroy() {
        use std::sync::atomic::AtomicUsize;
        static DESTROYED_PTR: AtomicUsize = AtomicUsize::new(0);
        static DESTROY_COUNT: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn track_destroy(p: Ptr) {
            DESTROYED_PTR.store(p as usize, Ordering::SeqCst);
            DESTROY_COUNT.fetch_add(1, Ordering::SeqCst);
        }

        DESTROYED_PTR.store(0, Ordering::SeqCst);
        DESTROY_COUNT.store(0, Ordering::SeqCst);

        let mut st = WlFrameCallbackState::new(track_destroy);
        let cb1 = 0x1111usize as Ptr;
        st.pending_cb = cb1;

        // Compositor delivers wl_callback::done: destroys proxy, clears pending, marks ready.
        unsafe { wl_frame_callback_done((&raw mut st).cast(), cb1, 42_000) };
        assert!(st.pending_cb.is_null());
        assert!(st.frame_ready);
        assert_eq!(st.done_seq, 1);
        assert_eq!(st.last_time_ms, 42_000);
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(DESTROYED_PTR.load(Ordering::SeqCst), cb1 as usize);

        // Window teardown while a second callback is still in flight destroys the pending proxy.
        let cb2 = 0x2222usize as Ptr;
        st.pending_cb = cb2;
        st.cleanup();
        assert!(st.pending_cb.is_null());
        assert!(!st.frame_ready);
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), 2);
        assert_eq!(DESTROYED_PTR.load(Ordering::SeqCst), cb2 as usize);

        // Idempotent cleanup must not double-destroy.
        st.cleanup();
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn wayland_fractional_scale_recomputes_layer_surface_physical_size_and_mutter_fallback_unlocks_dock_edge()
     {
        let mut out = vec![
            NativeEvent::Resize(200, 1080),
            NativeEvent::ScaleChanged(1.5),
        ];
        emit_preferred_scale_and_layer_resize(&mut out, 0, 1.5, Some((200, 1080)));
        assert_eq!(
            out,
            vec![
                NativeEvent::Resize(200, 1080),
                NativeEvent::ScaleChanged(1.5),
                NativeEvent::Resize(300, 1620),
            ],
            "layer surface must recompute physical (pw, ph) = configured * s without duplicating ScaleChanged"
        );

        let mut out2 = Vec::new();
        emit_preferred_scale_and_layer_resize(&mut out2, 0, 1.25, None);
        assert_eq!(out2, vec![NativeEvent::ScaleChanged(1.25)]);

        let opts = crate::shell::DockOptions::new(crate::shell::DockEdge::Left, 220, None);
        assert_eq!(
            effective_wayland_dock_edge(true, Some(&opts)),
            Some(crate::shell::DockEdge::Left)
        );
        assert_eq!(
            effective_wayland_dock_edge(false, Some(&opts)),
            None,
            "Mutter xdg_toplevel fallback (!dock_reserved) must not report a locked dock_edge"
        );
        assert_eq!(
            fallback_dock_surface_size(crate::shell::DockEdge::Left, 220, 1.5, (960, 1080)),
            (330, 1080)
        );
        assert_eq!(
            fallback_dock_surface_size(crate::shell::DockEdge::Bottom, 180, 2.0, (1440, 900)),
            (1440, 360)
        );
    }

    #[test]
    fn wayland_async_readiness_and_teardown_order_invariants() {
        let mut readiness = WaylandSurfaceReadiness::AwaitingInitialConfigure;
        assert!(
            !readiness.can_commit_buffer(),
            "unconfigured shell surface must defer buffer commit without blocking on roundtrip"
        );
        assert!(!readiness.on_configure(false));
        assert!(!readiness.can_commit_buffer());
        assert!(
            readiness.on_configure(true),
            "first configure transitions readiness to Ready and signals Expose"
        );
        assert!(readiness.can_commit_buffer());
        assert!(
            !readiness.on_configure(true),
            "subsequent configures must not re-trigger initial transition"
        );

        let teardown = [
            WaylandTeardownPhase::ShmSlots,
            WaylandTeardownPhase::RegistryAndRegState,
            WaylandTeardownPhase::SeatInputChildren,
            WaylandTeardownPhase::ShellAndExtensionProxies,
            WaylandTeardownPhase::FrameCallback,
            WaylandTeardownPhase::SurfaceAndSubsurface,
            WaylandTeardownPhase::BoxedXdgAndInputState,
            WaylandTeardownPhase::CoreGlobals,
            WaylandTeardownPhase::EventQueue,
            WaylandTeardownPhase::DisplayDisconnect,
            WaylandTeardownPhase::LibraryClose,
        ];
        let pos = |p: WaylandTeardownPhase| teardown.iter().position(|&x| x == p).expect("phase");
        assert!(
            pos(WaylandTeardownPhase::SurfaceAndSubsurface)
                < pos(WaylandTeardownPhase::BoxedXdgAndInputState),
            "wl_surface/wl_subsurface must be destroyed before freeing WlXdgState/WlInputState"
        );
        assert!(
            pos(WaylandTeardownPhase::SeatInputChildren)
                < pos(WaylandTeardownPhase::BoxedXdgAndInputState),
            "pointer/keyboard/text_input/data_device must be destroyed before freeing WlInputState"
        );
        assert!(
            pos(WaylandTeardownPhase::BoxedXdgAndInputState)
                < pos(WaylandTeardownPhase::EventQueue)
                && pos(WaylandTeardownPhase::EventQueue)
                    < pos(WaylandTeardownPhase::DisplayDisconnect)
                && pos(WaylandTeardownPhase::DisplayDisconnect)
                    < pos(WaylandTeardownPhase::LibraryClose),
            "listener boxes must drop before queue, display disconnect, and dlclose"
        );
    }

    #[test]
    fn wayland_set_visible_unmap_remap_resets_readiness_until_reconfigured() {
        // Configured xdg/layer shell surface: unmap resets readiness and xdg_configured.
        let mut readiness = WaylandSurfaceReadiness::Ready;
        let mut xdg_configured = true;
        assert_eq!(
            wayland_set_visible_transition(&mut readiness, &mut xdg_configured, true, false),
            WaylandVisibilityAction::Unmap
        );
        assert!(
            !readiness.can_commit_buffer(),
            "set_visible(false) on shell surface must reset readiness so no buffer attaches while unmapped"
        );
        assert!(!xdg_configured);

        // Remapping requests a fresh empty-commit configure handshake rather than reattaching an old buffer.
        assert_eq!(
            wayland_set_visible_transition(&mut readiness, &mut xdg_configured, true, true),
            WaylandVisibilityAction::RequestRemapConfigure
        );
        assert!(
            !readiness.can_commit_buffer(),
            "set_visible(true) must stay unready until fresh ack_configure arrives"
        );

        // Once the compositor delivers a fresh configure + ack_configure, readiness returns to Ready.
        xdg_configured = true;
        assert!(readiness.on_configure(xdg_configured));
        assert!(readiness.can_commit_buffer());

        // Redundant set_visible(true) while already configured does not reset readiness.
        assert_eq!(
            wayland_set_visible_transition(&mut readiness, &mut xdg_configured, true, true),
            WaylandVisibilityAction::ReattachOrExpose
        );
        assert!(readiness.can_commit_buffer());

        // Embedded subsurface (no shell configure) stays ready across hide/show.
        let mut sub_readiness = WaylandSurfaceReadiness::Ready;
        let mut sub_cfg = false;
        assert_eq!(
            wayland_set_visible_transition(&mut sub_readiness, &mut sub_cfg, false, false),
            WaylandVisibilityAction::Unmap
        );
        assert!(sub_readiness.can_commit_buffer());
        assert_eq!(
            wayland_set_visible_transition(&mut sub_readiness, &mut sub_cfg, false, true),
            WaylandVisibilityAction::ReattachOrExpose
        );
    }

    #[test]
    fn wayland_ime_cursor_rect_sends_enable_rect_commit_and_avoids_redundant_enable() {
        use std::sync::Mutex;

        static OPCODES: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn record_mf(
            _: Ptr,
            opcode: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            OPCODES.lock().expect("lock").push(opcode);
            std::ptr::null_mut()
        }

        OPCODES.lock().expect("lock").clear();
        let mut st = WlInputState::new_for_test(noop_destroy, record_mf, noop_add);
        let dummy_surf = 0x100usize as Ptr;
        let dummy_ti = 0x200usize as Ptr;
        st.surface = dummy_surf;
        st.text_input = dummy_ti;

        // Before `ti_enter`, setting cursor rect buffers it without sending protocol requests.
        st.ime.cursor_rect = Some(crate::LogicalRect::new(10.4, 20.6, 2.0, 16.0));
        st.apply_text_input_state();
        assert!(OPCODES.lock().expect("lock").is_empty());

        // `ti_enter` on our surface enables text input, sends `set_cursor_rectangle`, and commits.
        unsafe { ti_enter((&mut st as *mut WlInputState).cast(), dummy_ti, dummy_surf) };
        assert_eq!(*OPCODES.lock().expect("lock"), vec![1, 6, 7]);
        assert_eq!(st.ime.last_sent_rect, Some([10, 21, 2, 16]));

        // Identical rounded rect while already enabled is a no-op (no spam commits).
        OPCODES.lock().expect("lock").clear();
        st.ime.cursor_rect = Some(crate::LogicalRect::new(10.2, 20.9, 2.1, 16.0));
        st.apply_text_input_state();
        assert!(OPCODES.lock().expect("lock").is_empty());

        // Moving the caret while already enabled sends `set_cursor_rectangle` + `commit` only (no redundant `enable`).
        st.ime.cursor_rect = Some(crate::LogicalRect::new(44.0, 21.0, 1.0, 16.0));
        st.apply_text_input_state();
        assert_eq!(*OPCODES.lock().expect("lock"), vec![6, 7]);
        assert_eq!(st.ime.last_sent_rect, Some([44, 21, 1, 16]));

        // Clearing cursor rect disables + commits.
        OPCODES.lock().expect("lock").clear();
        st.ime.cursor_rect = None;
        st.apply_text_input_state();
        assert_eq!(*OPCODES.lock().expect("lock"), vec![2, 7]);
        assert!(!st.ime.enabled && st.ime.last_sent_rect.is_none());

        // Leaving while enabled resets state so next `ti_enter` re-enables cleanly.
        st.ime.cursor_rect = Some(crate::LogicalRect::new(5.0, 6.0, 3.0, 14.0));
        st.apply_text_input_state();
        assert!(st.ime.enabled);
        OPCODES.lock().expect("lock").clear();
        unsafe { ti_leave((&mut st as *mut WlInputState).cast(), dummy_ti, dummy_surf) };
        assert!(!st.ime.enabled && st.ime.last_sent_rect.is_none());
        unsafe { ti_enter((&mut st as *mut WlInputState).cast(), dummy_ti, dummy_surf) };
        assert_eq!(*OPCODES.lock().expect("lock"), vec![1, 6, 7]);
        assert_eq!(st.ime.last_sent_rect, Some([5, 6, 3, 14]));
    }

    #[test]
    fn wayland_hosted_keyboard_repeat_and_leave_clear_held() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            std::ptr::null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }

        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        let dummy_surf = 0x300usize as Ptr;
        st.surface = dummy_surf;
        st.keys = crate::keys::KeyGate::new_hosted();
        st.repeat.set_info(25, 100);
        let st_ptr: Ptr = (&mut st as *mut WlInputState).cast();

        // Enter surface.
        unsafe {
            wl_kb_enter(
                st_ptr,
                std::ptr::null_mut(),
                1,
                dummy_surf,
                std::ptr::null_mut(),
            )
        };
        let mut evs = Vec::new();
        st.events.drain_into(&mut evs);
        assert_eq!(evs, vec![NativeEvent::FocusChanged(true)]);

        // Unclaimed key (evdev 30 = 'a') passes to host and does not arm repeat.
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 2, 10, 30, 1) };
        // Even if text focus turns on mid-hold, wl_keyboard v10 repeat (state=2) stays with host.
        st.keys.set(
            &crate::KeyClaims {
                field: crate::FieldClaim::Text,
                ..crate::KeyClaims::default()
            },
            true,
        );
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 3, 20, 30, 2) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert!(
            matches!(
                evs.as_slice(),
                [
                    NativeEvent::KeyPassed {
                        key: NativeKey::Char('a'),
                        pressed: true,
                        ..
                    },
                    NativeEvent::KeyPassed {
                        key: NativeKey::Char('a'),
                        pressed: true,
                        ..
                    }
                ]
            ),
            "unclaimed press and mid-hold repeat must both pass to host: {evs:?}"
        );

        // Leave clears held ownership and disarms repeats.
        unsafe { wl_kb_leave(st_ptr, std::ptr::null_mut(), 4, dummy_surf) };
        unsafe {
            wl_kb_enter(
                st_ptr,
                std::ptr::null_mut(),
                5,
                dummy_surf,
                std::ptr::null_mut(),
            )
        };
        evs.clear();
        st.events.drain_into(&mut evs);

        // Now with Text claims active, fresh press of 'a' is admitted and arms repeat.
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 6, 30, 30, 1) };
        // Even if claims drop mid-hold, client-driven repeat stays admitted and uses live mods!
        st.keys.set(&crate::KeyClaims::default(), true);
        st.mods.shift = true;
        evs.clear();
        st.events.drain_into(&mut evs);
        let fired = st.repeat.fire_due_gated(
            Instant::now() + std::time::Duration::from_millis(150),
            st.mods,
            &mut st.keys,
            &mut st.events,
        );
        assert!(fired >= 1, "admitted key must continue repeating mid-hold");
        evs.clear();
        st.events.drain_into(&mut evs);
        assert!(
            matches!(
                evs.first(),
                Some(NativeEvent::KeyDown {
                    key: NativeKey::Char('a'),
                    mods: NativeMods { shift: true, .. },
                    repeat: true,
                    ..
                })
            ),
            "client-driven repeat must use live modifier state: {evs:?}"
        );
        // If `clear_held()` happens (e.g. focus loss), subsequent gated repeat stops cleanly.
        st.keys.clear_held();
        let fired_after_clear = st.repeat.fire_due_gated(
            Instant::now() + std::time::Duration::from_millis(300),
            st.mods,
            &mut st.keys,
            &mut st.events,
        );
        assert_eq!(
            fired_after_clear, 0,
            "after clear_held with empty claims, repeats must stop immediately"
        );
    }

    #[test]
    fn the_first_finger_is_the_pointer_and_a_second_one_is_ignored() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            std::ptr::null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        st.scale_state = ScaleState::new(2.0);
        let (d, none) = ((&raw mut st).cast::<c_void>(), std::ptr::null_mut());
        let px = |v: i32| v * 256;
        // SAFETY: `d` is the live state above, which the callbacks only use during the call.
        unsafe {
            wl_touch_down(d, none, 1, 0, none, 7, px(10), px(20));
            wl_touch_down(d, none, 2, 0, none, 8, px(90), px(90));
            wl_touch_motion(d, none, 0, 8, px(91), px(91));
            wl_touch_motion(d, none, 0, 7, px(12), px(20));
            wl_touch_up(d, none, 3, 0, 8);
            wl_touch_up(d, none, 4, 0, 7);
        }
        let mods = NativeMods::default();
        let mut events = Vec::new();
        st.events.drain_into(&mut events);
        assert_eq!(
            events,
            [
                NativeEvent::PointerEnter,
                NativeEvent::PointerMove(20.0, 40.0, mods),
                NativeEvent::PointerDown(NativeButton::Primary, 20.0, 40.0, mods),
                NativeEvent::PointerMove(24.0, 40.0, mods),
                NativeEvent::PointerUp(NativeButton::Primary, 24.0, 40.0, mods),
                NativeEvent::PointerLeave,
            ]
        );
    }

    #[test]
    fn wayland_reasoned_reset_and_outbound_drag_synthetic_release() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }

        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        st.scale_state = ScaleState::new(2.0);
        st.px = 15.0;
        st.py = 25.0;
        st.buttons_down.insert(NativeButton::Primary);
        let _ = st.keys.admit_and_resolve_key(
            Some(30),
            NativeKey::Char('a'),
            "a",
            NativeMods::default(),
            true,
            false,
        );
        st.raw_mods = 0x5;
        st.ime.on_enter(true);
        st.ime.on_preedit(Some("ni".into()));
        st.ime.on_done();
        st.ime.flush_into(&mut st.events);
        let mut drained = Vec::new();
        st.events.drain_into(&mut drained);

        // KeyboardLost clears KeyGate held state, raw_mods, IME preedit, but preserves held pointer buttons!
        st.reset_input(ResetReason::KeyboardLost);
        assert_eq!(
            st.keys.admit_and_resolve_key(
                Some(30),
                NativeKey::Char('x'),
                "",
                NativeMods::default(),
                false,
                false,
            ),
            (true, NativeKey::Char('x')),
            "KeyboardLost must clear KeyGate press-time identity"
        );
        assert_eq!(st.raw_mods, 0);
        assert!(st.buttons_down.contains(NativeButton::Primary));
        drained.clear();
        st.events.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![NativeEvent::Ime(super::super::NativeImeEvent::Clear)]
        );

        // Outbound drag end without native button-up synthesizes exactly one Primary PointerUp at last_pos.
        st.finish_outbound_drag_release();
        st.finish_outbound_drag_release();
        assert!(st.buttons_down.is_empty());
        drained.clear();
        st.events.drain_into(&mut drained);
        assert_eq!(
            drained,
            vec![NativeEvent::PointerUp(
                NativeButton::Primary,
                30.0,
                50.0,
                NativeMods::default()
            )]
        );

        // PointerLost cancels held pointer buttons and emits PointerCancel.
        st.buttons_down.insert(NativeButton::Secondary);
        st.reset_input(ResetReason::PointerLost);
        assert!(st.buttons_down.is_empty());
        drained.clear();
        st.events.drain_into(&mut drained);
        assert_eq!(drained, vec![NativeEvent::PointerCancel]);
    }

    #[test]
    fn evdev_key_maps_function_paging_and_insert_keys() {
        assert_eq!(evdev_key(104, false).0, NativeKey::PageUp);
        assert_eq!(evdev_key(109, false).0, NativeKey::PageDown);
        assert_eq!(evdev_key(110, false).0, NativeKey::Insert);
        for (code, n) in (59..=68).zip(1..=10).chain([(87, 11), (88, 12)]) {
            assert_eq!(evdev_key(code, false).0, NativeKey::F(n));
        }
    }

    #[test]
    fn wl_kb_mods_delivers_post_event_modifier_transitions_with_stationary_pointer() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            std::ptr::null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        let dummy_surf = 0x2000usize as Ptr;
        st.surface = dummy_surf;
        let st_ptr = (&raw mut st).cast::<c_void>();

        // Focus our surface.
        // SAFETY: `st_ptr` points to live `st` for the duration of the callback calls.
        unsafe {
            wl_kb_enter(
                st_ptr,
                std::ptr::null_mut(),
                1,
                dummy_surf,
                std::ptr::null_mut(),
            );
        }
        let mut evs = Vec::new();
        st.events.drain_into(&mut evs);
        assert_eq!(evs, vec![NativeEvent::FocusChanged(true)]);

        // 1. Compositor delivers standalone `wl_kb_mods` (Ctrl pressed: bit 4) -> must emit
        //    `ModifiersChanged` carrying post-event `ctrl: true`.
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_mods(st_ptr, std::ptr::null_mut(), 2, 4, 0, 0, 0) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(
            evs,
            vec![NativeEvent::ModifiersChanged(NativeMods {
                ctrl: true,
                ..NativeMods::default()
            })],
            "standalone wl_kb_mods(ctrl=true) must emit ModifiersChanged: {evs:?}"
        );

        // 2. Compositor delivers `wl_kb_key` (Ctrl release, evdev 29) BEFORE `wl_kb_mods(0)` in
        //    separate dispatches: after `wl_kb_mods(0)`, the emitted event must clear `ctrl`.
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 3, 20, 29, 0) };
        evs.clear();
        st.events.drain_into(&mut evs);
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_mods(st_ptr, std::ptr::null_mut(), 4, 0, 0, 0, 0) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(
            evs,
            vec![NativeEvent::ModifiersChanged(NativeMods::default())],
            "post-release wl_kb_mods(0) must emit ModifiersChanged clearing ctrl: {evs:?}"
        );

        // 3. Redundant identical `wl_kb_mods(0)` emits nothing.
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_mods(st_ptr, std::ptr::null_mut(), 5, 0, 0, 0, 0) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert!(
            evs.is_empty(),
            "unchanged wl_kb_mods must not emit redundant events: {evs:?}"
        );
    }

    #[test]
    fn wayland_shm_slot_selection_expands_to_triple_buffer_and_schedules_redraw_on_release() {
        // 1. Lazy initial state: no slots allocated yet -> picks slot 0, then slot 1.
        assert_eq!(
            select_shm_slot_initial(&[(false, false), (false, false), (false, false)], 0),
            ShmSlotDecision::Use(0)
        );
        assert_eq!(
            select_shm_slot_initial(&[(true, true), (false, false), (false, false)], 1),
            ShmSlotDecision::Use(1)
        );
        // Normal double-buffered idle reuse stays within 2 slots (never allocates 3rd slot).
        assert_eq!(
            select_shm_slot_initial(&[(true, false), (true, true), (false, false)], 1),
            ShmSlotDecision::Use(0)
        );

        // 2. Both double-buffered slots busy -> request dispatch, then expand to 3rd slot on demand.
        let both_busy = [(true, true), (true, true), (false, false)];
        assert_eq!(
            select_shm_slot_initial(&both_busy, 0),
            ShmSlotDecision::DispatchThenRetry
        );
        assert_eq!(
            select_shm_slot_after_dispatch(&both_busy, 0),
            ShmSlotDecision::Use(2)
        );

        // 3. All 3 slots busy -> skip gracefully under backpressure instead of failing.
        let all_busy = [(true, true), (true, true), (true, true)];
        assert_eq!(
            select_shm_slot_initial(&all_busy, 0),
            ShmSlotDecision::DispatchThenRetry
        );
        assert_eq!(
            select_shm_slot_after_dispatch(&all_busy, 0),
            ShmSlotDecision::SkipBackpressure
        );

        // 4. `wl_buffer_release` clears busy and triggers redraw + wake when backpressure was waiting.
        let waiting = Arc::new(AtomicBool::new(true));
        let redraw = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeFd::new());
        let rel = Box::into_raw(Box::new(ShmSlotRelease {
            busy: AtomicBool::new(true),
            backpressure_waiting: Arc::clone(&waiting),
            redraw_ready: Arc::clone(&redraw),
            wake: Arc::clone(&wake),
        }));
        // SAFETY: `rel` is a valid heap-allocated `ShmSlotRelease`.
        unsafe { wl_buffer_release(rel.cast(), std::ptr::null_mut()) };
        assert!(!unsafe { (*rel).busy.load(Ordering::Acquire) });
        assert!(!waiting.load(Ordering::Acquire));
        assert!(
            redraw.load(Ordering::Acquire),
            "wl_buffer_release must schedule redraw when present_rgba8 skipped under backpressure"
        );
        // SAFETY: `rel` was allocated above via `Box::into_raw` and is no longer referenced.
        unsafe { drop(Box::from_raw(rel)) };
    }

    #[test]
    fn wayland_surface_scale_plan_without_viewport_enforces_buffer_divisibility() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            for (w, h) in [
                (875, 525),
                (901, 601),
                (1201, 801),
                (750, 450),
                (1200, 800),
                (1, 1),
            ] {
                let (bs, dst) = surface_scale_plan(w, h, scale, false, 4);
                assert!(dst.is_none());
                let bs = bs.expect("compositor v4 must set integer buffer_scale");
                assert!(bs >= 1, "buffer_scale must be >= 1");
                assert_eq!(
                    w % (bs as u32),
                    0,
                    "buf_w={w} must be divisible by buffer_scale={bs} (scale={scale})"
                );
                assert_eq!(
                    h % (bs as u32),
                    0,
                    "buf_h={h} must be divisible by buffer_scale={bs} (scale={scale})"
                );
            }
        }
        assert_eq!(
            surface_scale_plan(875, 525, 1.75, false, 4),
            (Some(1), None)
        );
        assert_eq!(surface_scale_plan(901, 601, 1.5, false, 4), (Some(1), None));
        assert_eq!(
            surface_scale_plan(1200, 800, 2.0, false, 4),
            (Some(2), None)
        );
    }

    #[test]
    fn wayland_shift_released_before_key_does_not_leak_keygate_or_forward_stray_release() {
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            std::ptr::null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        let dummy_surf = 0xBEEFusize as Ptr;
        st.surface = dummy_surf;
        st.keys = crate::keys::KeyGate::new_hosted();
        st.keys.set(
            &crate::KeyClaims {
                field: crate::FieldClaim::Text,
                ..crate::KeyClaims::default()
            },
            true,
        );
        let st_ptr = (&raw mut st).cast::<c_void>();
        // SAFETY: `st_ptr` points to live `st`.
        unsafe {
            wl_kb_enter(
                st_ptr,
                std::ptr::null_mut(),
                1,
                dummy_surf,
                std::ptr::null_mut(),
            );
        }
        st.mods.shift = true;
        let mut evs = Vec::new();
        st.events.drain_into(&mut evs);

        // Press Shift+1 (evdev 2 -> '!').
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 2, 10, 2, 1) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert!(
            matches!(
                evs.as_slice(),
                [NativeEvent::KeyDown {
                    key: NativeKey::Char('!'),
                    ..
                }]
            ),
            "Shift+1 must be admitted as Char('!'): {evs:?}"
        );

        // Release Shift and blur the text field before releasing evdev 2 (which now maps to '1').
        st.mods.shift = false;
        st.keys.set(&crate::KeyClaims::default(), true);
        // SAFETY: `st_ptr` points to live `st`.
        unsafe { wl_kb_key(st_ptr, std::ptr::null_mut(), 3, 20, 2, 0) };
        evs.clear();
        st.events.drain_into(&mut evs);
        assert!(
            matches!(
                evs.as_slice(),
                [NativeEvent::KeyUp {
                    key: NativeKey::Char('!'),
                    ..
                }]
            ),
            "releasing 1 after Shift-up must deliver matching KeyUp without leaking KeyPassed to host: {evs:?}"
        );
    }

    #[test]
    fn wayland_outbound_drag_releases_on_drop_or_cancel_and_pointer_lost_emits_cancel() {
        use matari_audio_drag_and_drop as dnd;
        use std::io;
        struct P(Option<dnd::WaylandReporter>);
        impl dnd::WaylandRuntimePort for &mut P {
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
        struct A<'a>(&'a mut P);
        impl dnd::ToolkitAdapter for A<'_> {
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
        unsafe extern "C" fn noop_destroy(_: Ptr) {}
        unsafe extern "C" fn noop_mf(
            _: Ptr,
            _: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            null_mut()
        }
        unsafe extern "C" fn noop_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }

        let tmp = std::env::temp_dir().join(format!("morf_wl_p3_{}.wav", std::process::id()));
        std::fs::write(&tmp, b"RIFF").unwrap();
        let make_src = |st_ptr: *mut WlInputState| {
            let (mut ctrl, mut p) = (dnd::Controller::new(), P(None));
            ctrl.start_outbound(
                &mut A(&mut p),
                dnd::FileSet::try_from_paths([tmp.clone()]).unwrap(),
            )
            .unwrap();
            let mut src =
                super::super::dnd_outbound::make_test_source(Vec::new(), p.0.take().unwrap());
            src.bind_input(st_ptr);
            (ctrl, src)
        };

        let mut st = WlInputState::new_for_test(noop_destroy, noop_mf, noop_add);
        st.scale_state = ScaleState::new(2.0);
        st.px = 20.0;
        st.py = 30.0;
        let st_raw = &raw mut st;
        let st_ptr = st_raw.cast::<c_void>();

        // 1. Primary press sets buttons_down; drop_performed immediately releases Primary
        //    BEFORE dnd_finished arrives, and a late dnd_finished after a new press MUST NOT
        //    release the user's new Primary press.
        unsafe { wl_ptr_button(st_ptr, null_mut(), 10, 100, 0x110, 1) };
        assert!(st.buttons_down.contains(NativeButton::Primary));
        let (_c1, mut src1) = make_src(st_raw);
        src1.on_drop_performed();
        assert!(
            !st.buttons_down.contains(NativeButton::Primary),
            "on_drop_performed must release Primary immediately"
        );
        unsafe { wl_ptr_button(st_ptr, null_mut(), 11, 105, 0x110, 1) };
        assert!(st.buttons_down.contains(NativeButton::Primary));
        src1.on_dnd_finished(); // late completion must NOT release the new Primary press
        assert!(
            st.buttons_down.contains(NativeButton::Primary),
            "late on_dnd_finished after on_drop_performed must not release a subsequent Primary press"
        );
        let mut evs = Vec::new();
        st.events.drain_into(&mut evs);
        let m = NativeMods::default();
        assert_eq!(
            evs,
            vec![
                NativeEvent::PointerDown(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerUp(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerDown(NativeButton::Primary, 40.0, 60.0, m),
            ]
        );

        // 1b. Late on_cancelled following on_drop_performed must also NOT release a subsequent Primary press.
        let (_c1b, mut src1b) = make_src(st_raw);
        src1b.on_drop_performed();
        assert!(!st.buttons_down.contains(NativeButton::Primary));
        unsafe { wl_ptr_button(st_ptr, null_mut(), 111, 106, 0x110, 1) };
        assert!(st.buttons_down.contains(NativeButton::Primary));
        src1b.on_cancelled();
        assert!(
            st.buttons_down.contains(NativeButton::Primary),
            "late on_cancelled after on_drop_performed must not release a subsequent Primary press"
        );
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(
            evs,
            vec![
                NativeEvent::PointerUp(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerDown(NativeButton::Primary, 40.0, 60.0, m),
            ]
        );

        // 2. on_cancelled also releases Primary immediately; explicit wl_ptr_button up clears bit.
        let (_c2, mut src2) = make_src(st_raw);
        src2.on_cancelled();
        assert!(!st.buttons_down.contains(NativeButton::Primary));
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(
            evs,
            vec![NativeEvent::PointerUp(NativeButton::Primary, 40.0, 60.0, m)]
        );

        // 3. Owed-Up guard: if Primary is still held when a new Primary press arrives, emit Up first.
        unsafe { wl_ptr_button(st_ptr, null_mut(), 12, 110, 0x110, 1) };
        unsafe { wl_ptr_button(st_ptr, null_mut(), 13, 120, 0x110, 1) };
        unsafe { wl_ptr_button(st_ptr, null_mut(), 14, 130, 0x110, 0) };
        assert!(st.buttons_down.is_empty());
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(
            evs,
            vec![
                NativeEvent::PointerDown(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerUp(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerDown(NativeButton::Primary, 40.0, 60.0, m),
                NativeEvent::PointerUp(NativeButton::Primary, 40.0, 60.0, m),
            ]
        );

        // 4. PointerLost clears held buttons and emits PointerCancel without touching keyboard state.
        st.buttons_down.insert(NativeButton::Secondary);
        let _ = st.keys.admit_and_resolve_key(
            Some(30),
            NativeKey::Char('!'),
            "!",
            NativeMods::default(),
            true,
            false,
        );
        st.raw_mods = 0x4;
        st.reset_input(ResetReason::PointerLost);
        assert!(st.buttons_down.is_empty());
        assert_eq!(
            st.keys.admit_and_resolve_key(
                Some(30),
                NativeKey::Char('1'),
                "",
                NativeMods::default(),
                false,
                false,
            ),
            (true, NativeKey::Char('!')),
            "PointerLost must preserve KeyGate held state"
        );
        assert_eq!(st.raw_mods, 0x4);
        evs.clear();
        st.events.drain_into(&mut evs);
        assert_eq!(evs, vec![NativeEvent::PointerCancel]);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wayland_xdg_surface_configure_acks_without_bare_commit() {
        thread_local! {
            static OPS: std::cell::RefCell<Vec<(usize, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn record_mf(
            proxy: Ptr,
            opcode: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            OPS.with(|v| v.borrow_mut().push((proxy as usize, opcode)));
            null_mut()
        }
        OPS.with(|v| v.borrow_mut().clear());
        let dummy_surf = 0x1000usize as Ptr;
        let dummy_xdg = 0x2000usize as Ptr;
        let mut st = WlXdgState {
            marshal_flags: record_mf,
            surface: dummy_surf,
            compositor_ver: 4,
            input: null_mut(),
            configured: false,
            configure_seq: 0,
            close_pending: false,
            pending_resize: None,
            scale: 1.0,
            bounds_logical: None,
            outputs: WaylandOutputTracker::default(),
            ext_bg_caps: 0,
            layer_configured: None,
            decoration: WaylandDecorationState::new(false, false),
        };
        unsafe {
            xdg_surface_configure((&raw mut st).cast(), dummy_xdg, 42);
        }
        assert!(st.configured);
        let ops = OPS.with(|v| v.borrow().clone());
        assert_eq!(
            ops,
            vec![(dummy_xdg as usize, 4)],
            "xdg_surface_configure must ack_configure(serial) without a premature bare wl_surface.commit()"
        );
        assert_eq!(st.configure_seq, 1);
    }

    #[test]
    fn wayland_standalone_host_surface_attaches_buffer_and_commits_on_configure_and_resize() {
        thread_local! {
            static OPS: std::cell::RefCell<Vec<(usize, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn record_mf(
            proxy: Ptr,
            opcode: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            OPS.with(|v| v.borrow_mut().push((proxy as usize, opcode)));
            null_mut()
        }
        unsafe extern "C" fn noop_flush(_: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn noop_i32(_: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn noop_disp_q(_: Ptr, _: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn noop_void(_: Ptr) {}
        unsafe extern "C" fn noop_connect(_: *const c_char) -> Ptr {
            null_mut()
        }
        unsafe extern "C" fn noop_add_listener(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        OPS.with(|v| v.borrow_mut().clear());

        let dummy_surf = 0x1000usize as Ptr;
        let dummy_xdg = 0x2000usize as Ptr;
        let dummy_toplevel = 0x3000usize as Ptr;
        let dummy_viewport = 0x4000usize as Ptr;
        let dummy_buf = 0x5000usize as Ptr;

        let mut xdg_state = Box::new(WlXdgState {
            marshal_flags: record_mf,
            surface: dummy_surf,
            compositor_ver: 4,
            input: null_mut(),
            scale: 1.0,
            configured: false,
            configure_seq: 0,
            close_pending: false,
            pending_resize: None,
            bounds_logical: None,
            outputs: WaylandOutputTracker::default(),
            ext_bg_caps: 0,
            layer_configured: None,
            decoration: WaylandDecorationState::new(false, false),
        });

        let mut slot0 = ShmSlot::empty();
        slot0.w = 1;
        slot0.h = 1;
        slot0.size = 4;
        slot0.ptr = 0x6000usize as Ptr;
        slot0.buffer = dummy_buf;

        let mut win = WaylandWindow {
            slots: [slot0, ShmSlot::empty(), ShmSlot::empty()],
            next_slot: 0,
            last_presented_slot: None,
            last_cpu_present_deferred: false,
            shm_backpressure_waiting: Arc::new(AtomicBool::new(false)),
            shm_redraw_ready: Arc::new(AtomicBool::new(false)),
            layer_surface: null_mut(),
            xdg_decoration: null_mut(),
            xdg_toplevel: dummy_toplevel,
            xdg_surface: dummy_xdg,
            clap_embedded: null_mut(),
            zxdg_imported: null_mut(),
            ext_bg_surf: null_mut(),
            kde_blur: null_mut(),
            viewport: dummy_viewport,
            frac_scale: null_mut(),
            subsurface: null_mut(),
            surface: dummy_surf,
            frame_cb: null_mut(),
            xdg_state: &raw mut *xdg_state,
            input: null_mut(),
            reg_state: null_mut(),
            fallback_epoll: None,
            text_input_mgr: null_mut(),
            cursor_manager: null_mut(),
            data_manager: null_mut(),
            seat: null_mut(),
            outputs: Vec::new(),
            xdg_output_mgr: null_mut(),
            layer_shell: null_mut(),
            layer_shell_ver: 0,
            xdg_wm_base: null_mut(),
            xdg_decoration_mgr: null_mut(),
            clap_embed: null_mut(),
            zxdg_importer: null_mut(),
            xdg_activation: null_mut(),
            ext_bg_mgr: null_mut(),
            kde_blur_mgr: null_mut(),
            viewporter: null_mut(),
            frac_mgr: null_mut(),
            subcompositor: null_mut(),
            shm: null_mut(),
            compositor: null_mut(),
            compositor_ver: 4,
            registry: null_mut(),
            queue: null_mut(),
            dpy: null_mut(),
            lib: null_mut(),
            owns_display: false,
            is_nested: false,
            readiness: WaylandSurfaceReadiness::AwaitingInitialConfigure,
            dock_options: None,
            dock_reserved: false,
            granted_backdrop: crate::Backdrop::Opaque,
            backdrop_region: None,
            pending_surface_geometry: false,
            pending_backdrop: false,
            buf_w: 800,
            buf_h: 600,
            host_backdrop_size: None,
            host_backdrop_seq: 0,
            resizable: true,
            scale: 1.0,
            wake: Arc::new(WakeFd::new()),
            bgra: Vec::new(),
            last_transient: None,
            last_activation_token: None,
            disconnected: false,
            close_pending: false,
            wants_write: false,
            destroyed: false,
            fns: WaylandFns {
                connect: noop_connect,
                connect_fd: None,
                disconnect: noop_void,
                get_fd: noop_i32,
                flush: noop_flush,
                dispatch_pending: noop_i32,
                prepare_read: noop_i32,
                read_events: noop_i32,
                cancel_read: noop_void,
                create_queue: None,
                queue_destroy: None,
                proxy_set_queue: None,
                proxy_create_wrapper: None,
                proxy_wrapper_destroy: None,
                dispatch_queue_pending: Some(noop_disp_q),
                prepare_read_queue: Some(noop_disp_q),
                marshal_flags: record_mf,
                proxy_add_listener: noop_add_listener,
                proxy_destroy: noop_void,
                registry_iface: null(),
                compositor_iface: null(),
                shm_iface: null(),
                shm_pool_iface: null(),
                buffer_iface: null(),
                surface_iface: null(),
                region_iface: null(),
                subcompositor_iface: null(),
                subsurface_iface: null(),
                seat_iface: null(),
                pointer_iface: null(),
                keyboard_iface: null(),
                touch_iface: null(),
                callback_iface: null(),
                output_iface: null(),
            },
        };

        // 1. Before xdg_surface::configure arrives, must NOT attach/commit any buffer.
        assert!(
            !win.commit_standalone_host_surface(800, 600),
            "MORF#539: must not commit standalone host surface before initial xdg_surface::configure"
        );
        assert!(OPS.with(|v| v.borrow().is_empty()));

        // 2. Upon xdg_surface::configure -> readiness becomes Ready -> must attach buffer, set
        //    viewport destination + window geometry, damage, and commit the parent wl_surface.
        unsafe {
            xdg_surface_configure((&raw mut *xdg_state).cast(), dummy_xdg, 7);
        }
        assert!(win.readiness.on_configure(xdg_state.configured));
        OPS.with(|v| v.borrow_mut().clear());

        assert!(
            win.commit_standalone_host_surface(800, 600),
            "MORF#539: parent xdg_toplevel wl_surface must receive buffer attach + commit after configure"
        );
        let ops = OPS.with(|v| v.borrow().clone());
        assert_eq!(
            ops,
            vec![
                (dummy_surf as usize, 8),     // set_buffer_scale(1)
                (dummy_viewport as usize, 2), // wp_viewport::set_destination(800, 600)
                (dummy_xdg as usize, 3),      // xdg_surface::set_window_geometry(0, 0, 800, 600)
                (dummy_surf as usize, 1),     // wl_surface::attach(buf, 0, 0)
                (dummy_surf as usize, 9),     // wl_surface::damage_buffer(0, 0, 1, 1)
                (dummy_surf as usize, 6),     // wl_surface::commit()
            ],
            "MORF#539: standalone parent surface must attach buffer + commit in valid xdg-shell order"
        );

        // 3. Redundant call with identical size & configure_seq is a no-op.
        OPS.with(|v| v.borrow_mut().clear());
        assert!(!win.commit_standalone_host_surface(800, 600));
        assert!(OPS.with(|v| v.borrow().is_empty()));

        // 4. Subsequent resize or configure re-commits with updated viewport/geometry.
        assert!(win.commit_standalone_host_surface(960, 720));
        let ops2 = OPS.with(|v| v.borrow().clone());
        assert!(
            ops2.contains(&(dummy_surf as usize, 1)) && ops2.contains(&(dummy_surf as usize, 6)),
            "MORF#539: resize must re-attach & commit parent surface; got {ops2:?}"
        );

        // Prevent Drop from freeing mock non-heap pointers.
        win.slots[0].buffer = null_mut();
        win.slots[0].ptr = null_mut();
        win.xdg_state = null_mut();
        win.surface = null_mut();
        win.xdg_surface = null_mut();
        win.xdg_toplevel = null_mut();
        win.viewport = null_mut();
        win.destroyed = true;
    }

    #[test]
    fn wayland_surface_scale_plan_fractional_odd_even_does_not_oscillate() {
        for scale in [1.25, 1.5, 1.75, 2.5] {
            for w in 900..=908u32 {
                assert_eq!(
                    surface_scale_plan(w, 600, scale, false, 4),
                    (Some(1), None),
                    "fractional scale {scale} without wp_viewporter must not oscillate across odd/even width {w}"
                );
            }
        }
        for lw in 400..=406u32 {
            assert_eq!(
                surface_scale_plan(lw * 2, 600, 2.0, false, 4),
                (Some(2), None),
                "exact integer 2.0 scale must stay stably at buffer_scale=2"
            );
        }
    }

    #[test]
    fn wayland_staged_state_applies_atomically_for_gpu_and_shm_and_eagain_keeps_slot_busy() {
        thread_local! {
            static CALLS: std::cell::RefCell<Vec<(usize, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
            static FLUSH_MODE: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
            static FLUSH_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "C" fn stub_connect(_: *const c_char) -> Ptr {
            null_mut()
        }
        unsafe extern "C" fn stub_disconnect(_: Ptr) {}
        unsafe extern "C" fn stub_disp(_: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn stub_cancel(_: Ptr) {}
        unsafe extern "C" fn stub_get_fd(_: Ptr) -> c_int {
            -1
        }
        unsafe extern "C" fn stub_destroy(_: Ptr) {}
        unsafe extern "C" fn stub_add(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        unsafe extern "C" fn stub_flush(_: Ptr) -> c_int {
            FLUSH_COUNT.with(|c| c.set(c.get() + 1));
            match FLUSH_MODE.with(std::cell::Cell::get) {
                0 => 0,
                1 => {
                    // Simulate EAGAIN (WouldBlock) on wl_display_flush.
                    unsafe extern "C" {
                        fn __errno_location() -> *mut c_int;
                    }
                    unsafe {
                        *__errno_location() = 11; // EAGAIN on Linux
                    }
                    -1
                }
                _ => {
                    unsafe extern "C" {
                        fn __errno_location() -> *mut c_int;
                    }
                    unsafe {
                        *__errno_location() = 32; // EPIPE on Linux
                    }
                    -1
                }
            }
        }
        unsafe extern "C" fn record_mf(
            proxy: Ptr,
            opcode: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            CALLS.with(|v| v.borrow_mut().push((proxy as usize, opcode)));
            0x9999usize as Ptr
        }

        let dummy_surf = 0x1111usize as Ptr;
        let dummy_vp = 0x2222usize as Ptr;
        let dummy_comp = 0x3333usize as Ptr;
        let dummy_dpy = 0x4444usize as Ptr;
        let dummy_buf = 0x5555usize as Ptr;
        let dummy_region_iface = 0x6666usize as *const c_void;

        let fns = WaylandFns {
            connect: stub_connect,
            connect_fd: None,
            disconnect: stub_disconnect,
            dispatch_pending: stub_disp,
            prepare_read: stub_disp,
            read_events: stub_disp,
            cancel_read: stub_cancel,
            flush: stub_flush,
            get_fd: stub_get_fd,
            marshal_flags: record_mf,
            proxy_destroy: stub_destroy,
            proxy_add_listener: stub_add,
            create_queue: None,
            queue_destroy: None,
            proxy_set_queue: None,
            proxy_create_wrapper: None,
            proxy_wrapper_destroy: None,
            dispatch_queue_pending: None,
            prepare_read_queue: None,
            registry_iface: null(),
            compositor_iface: null(),
            shm_iface: null(),
            shm_pool_iface: null(),
            buffer_iface: null(),
            callback_iface: null(),
            surface_iface: null(),
            subcompositor_iface: null(),
            subsurface_iface: null(),
            seat_iface: null(),
            pointer_iface: null(),
            keyboard_iface: null(),
            touch_iface: null(),
            output_iface: null(),
            region_iface: dummy_region_iface,
        };

        let mut win = WaylandWindow {
            slots: std::array::from_fn(|_| ShmSlot::empty()),
            next_slot: 0,
            last_presented_slot: None,
            last_cpu_present_deferred: false,
            shm_backpressure_waiting: Arc::new(AtomicBool::new(false)),
            shm_redraw_ready: Arc::new(AtomicBool::new(false)),
            layer_surface: null_mut(),
            xdg_decoration: null_mut(),
            xdg_toplevel: null_mut(),
            xdg_surface: null_mut(),
            clap_embedded: null_mut(),
            zxdg_imported: null_mut(),
            ext_bg_surf: null_mut(),
            kde_blur: null_mut(),
            viewport: dummy_vp,
            frac_scale: null_mut(),
            subsurface: null_mut(),
            surface: dummy_surf,
            frame_cb: null_mut(),
            xdg_state: null_mut(),
            input: null_mut(),
            reg_state: null_mut(),
            fallback_epoll: None,
            text_input_mgr: null_mut(),
            cursor_manager: null_mut(),
            data_manager: null_mut(),
            seat: null_mut(),
            outputs: Vec::new(),
            xdg_output_mgr: null_mut(),
            layer_shell: null_mut(),
            layer_shell_ver: 0,
            xdg_wm_base: null_mut(),
            xdg_decoration_mgr: null_mut(),
            clap_embed: null_mut(),
            zxdg_importer: null_mut(),
            xdg_activation: null_mut(),
            ext_bg_mgr: null_mut(),
            kde_blur_mgr: null_mut(),
            viewporter: null_mut(),
            frac_mgr: null_mut(),
            subcompositor: null_mut(),
            shm: null_mut(),
            compositor: dummy_comp,
            compositor_ver: 4,
            registry: null_mut(),
            queue: null_mut(),
            dpy: dummy_dpy,
            lib: null_mut(),
            owns_display: false,
            is_nested: false,
            readiness: WaylandSurfaceReadiness::Ready,
            dock_options: None,
            dock_reserved: false,
            granted_backdrop: crate::Backdrop::Opaque,
            backdrop_region: None,
            pending_surface_geometry: false,
            pending_backdrop: false,
            buf_w: 400,
            buf_h: 300,
            host_backdrop_size: None,
            host_backdrop_seq: 0,
            resizable: true,
            scale: 1.0,
            wake: Arc::new(WakeFd::new()),
            bgra: Vec::new(),
            last_transient: None,
            last_activation_token: None,
            disconnected: false,
            close_pending: false,
            wants_write: false,
            destroyed: false,
            fns,
        };

        CALLS.with(|v| v.borrow_mut().clear());
        FLUSH_MODE.with(|m| m.set(0));
        FLUSH_COUNT.with(|c| c.set(0));

        // 1. Staging resize + scale + backdrop must NOT eagerly marshal viewport/scale/commit.
        win.resize(900, 600);
        win.set_scale(1.5);
        let _ = win.set_backdrop(crate::Backdrop::Opaque);
        assert!(
            CALLS.with(|v| v.borrow().is_empty()),
            "resize/set_scale/set_backdrop must stage state without eager protocol calls"
        );
        assert_eq!(FLUSH_COUNT.with(std::cell::Cell::get), 0);

        // 2. prepare_gpu_present flushes staged state WITHOUT wl_surface.commit (opcode 6).
        win.prepare_gpu_present(900, 600);
        let gpu_calls = CALLS.with(|v| v.borrow().clone());
        assert!(
            gpu_calls.contains(&(dummy_surf as usize, 8)),
            "prepare_gpu_present must set_buffer_scale"
        );
        assert!(
            gpu_calls.contains(&(dummy_vp as usize, 2)),
            "prepare_gpu_present must marshal wp_viewport.set_destination"
        );
        assert!(
            !gpu_calls.contains(&(dummy_surf as usize, 6)),
            "prepare_gpu_present must NOT call wl_surface.commit (Vulkan commits atomically)"
        );
        assert_eq!(FLUSH_COUNT.with(std::cell::Cell::get), 1);

        // 3. SHM present_rgba8 with EAGAIN flush keeps slot busy and marks wants_write=true.
        let mut backing = vec![0u8; 4 * 4 * 4];
        let rel = Box::into_raw(Box::new(ShmSlotRelease {
            busy: AtomicBool::new(false),
            backpressure_waiting: Arc::clone(&win.shm_backpressure_waiting),
            redraw_ready: Arc::clone(&win.shm_redraw_ready),
            wake: Arc::clone(&win.wake),
        }));
        win.slots[0] = ShmSlot {
            pool: null_mut(),
            buffer: dummy_buf,
            fd: -1,
            ptr: backing.as_mut_ptr().cast(),
            size: backing.len(),
            w: 4,
            h: 4,
            release: rel,
        };
        CALLS.with(|v| v.borrow_mut().clear());
        FLUSH_MODE.with(|m| m.set(1)); // EAGAIN
        let rgba = vec![255u8; 4 * 4 * 4];
        assert!(
            win.present_rgba8(4, 4, &rgba).is_ok(),
            "EAGAIN flush must not falsely fail SHM presentation"
        );
        assert!(win.wants_write, "EAGAIN must set wants_write for EPOLLOUT");
        assert!(!win.disconnected);
        assert!(
            win.slots[0].is_busy(),
            "EAGAIN must keep committed SHM slot busy while compositor still owns it"
        );
        assert!(
            !win.cpu_present_deferred(),
            "committed SHM frame must not be marked cpu_present_deferred"
        );
        let shm_calls = CALLS.with(|v| v.borrow().clone());
        let vp_pos = shm_calls
            .iter()
            .position(|&c| c == (dummy_vp as usize, 2))
            .expect("wp_viewport.set_destination");
        let attach_pos = shm_calls
            .iter()
            .position(|&c| c == (dummy_surf as usize, 1))
            .expect("wl_surface.attach");
        let commit_pos = shm_calls
            .iter()
            .position(|&c| c == (dummy_surf as usize, 6))
            .expect("wl_surface.commit");
        assert!(
            vp_pos < attach_pos && attach_pos < commit_pos,
            "staged surface state must precede attach and commit: {shm_calls:?}"
        );

        // 3b. When all 3 SHM slots are busy (backpressure), present_rgba8 returns Ok(())
        // without committing and marks cpu_present_deferred() == true.
        let mut extra_bufs = [[0u8; 4 * 4 * 4]; 2];
        let extra_rels = [
            Box::into_raw(Box::new(ShmSlotRelease {
                busy: AtomicBool::new(true),
                backpressure_waiting: Arc::clone(&win.shm_backpressure_waiting),
                redraw_ready: Arc::clone(&win.shm_redraw_ready),
                wake: Arc::clone(&win.wake),
            })),
            Box::into_raw(Box::new(ShmSlotRelease {
                busy: AtomicBool::new(true),
                backpressure_waiting: Arc::clone(&win.shm_backpressure_waiting),
                redraw_ready: Arc::clone(&win.shm_redraw_ready),
                wake: Arc::clone(&win.wake),
            })),
        ];
        for (slot_idx, (buf, &extra_rel)) in
            extra_bufs.iter_mut().zip(extra_rels.iter()).enumerate()
        {
            win.slots[slot_idx + 1] = ShmSlot {
                fd: -1,
                ptr: buf.as_mut_ptr().cast(),
                size: buf.len(),
                pool: null_mut(),
                buffer: (0x5200 + slot_idx * 0x100) as Ptr,
                w: 4,
                h: 4,
                release: extra_rel,
            };
        }
        FLUSH_MODE.with(|m| m.set(0));
        assert!(
            win.present_rgba8(4, 4, &rgba).is_ok(),
            "SHM backpressure skip must return Ok(())"
        );
        assert!(
            win.cpu_present_deferred(),
            "SHM backpressure skip must report cpu_present_deferred() == true"
        );

        // 4. Fatal non-EAGAIN flush error (EPIPE) marks disconnected and returns PresentFailed.
        win.slots[0].set_busy(false);
        FLUSH_MODE.with(|m| m.set(2)); // EPIPE
        assert_eq!(
            win.present_rgba8(4, 4, &rgba),
            Err(WindowError::PresentFailed)
        );
        assert!(win.disconnected);

        // Clean up test fixtures without running real libwayland destroy calls.
        win.destroyed = true;
        unsafe {
            drop(Box::from_raw(rel));
            for extra_rel in extra_rels {
                drop(Box::from_raw(extra_rel));
            }
        }
    }

    #[test]
    fn wayland_decoration_negotiation_handles_ssd_csd_and_compositor_override() {
        // Compositor does NOT advertise zxdg_decoration_manager_v1 (e.g., GNOME Mutter).
        let gnome = WaylandDecorationState::new(false, true);
        assert_eq!(gnome.effective(), WaylandDecorationMode::ClientSide);
        assert!(gnome.needs_csd_chrome());

        // Compositor advertises zxdg_decoration_manager_v1 (e.g., KDE/Sway/Hyprland).
        let mut kde = WaylandDecorationState::new(true, true);
        assert_eq!(kde.effective(), WaylandDecorationMode::ServerSide);
        assert!(!kde.needs_csd_chrome());
        // Compositor confirms SSD (mode=2).
        assert_eq!(
            kde.on_compositor_configure(2),
            WaylandDecorationMode::ServerSide
        );
        assert_eq!(kde.effective(), WaylandDecorationMode::ServerSide);
        assert!(!kde.needs_csd_chrome());
        // Compositor switches/forces CSD (mode=1) — authoritative override.
        assert_eq!(
            kde.on_compositor_configure(1),
            WaylandDecorationMode::ClientSide
        );
        assert_eq!(kde.effective(), WaylandDecorationMode::ClientSide);
        assert!(kde.needs_csd_chrome());
        // Unknown wire mode safely degrades to ClientSide.
        assert_eq!(
            kde.on_compositor_configure(99),
            WaylandDecorationMode::ClientSide
        );
        assert!(kde.needs_csd_chrome());
    }

    #[test]
    fn wayland_csd_hit_testing_covers_edges_corners_titlebar_and_tiny_windows() {
        let (lw, lh) = (400.0, 300.0);
        assert_eq!(
            hit_test_wayland_csd(2.0, 2.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::TopLeft)
        );
        assert_eq!(
            hit_test_wayland_csd(398.0, 2.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::TopRight)
        );
        assert_eq!(
            hit_test_wayland_csd(2.0, 298.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::BottomLeft)
        );
        assert_eq!(
            hit_test_wayland_csd(398.0, 298.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::BottomRight)
        );
        assert_eq!(
            hit_test_wayland_csd(200.0, 2.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::Top)
        );
        assert_eq!(
            hit_test_wayland_csd(200.0, 298.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::Bottom)
        );
        assert_eq!(
            hit_test_wayland_csd(2.0, 150.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::Left)
        );
        assert_eq!(
            hit_test_wayland_csd(398.0, 150.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::Resize(WaylandResizeEdge::Right)
        );
        // Titlebar interior triggers Move; body interior triggers None.
        assert_eq!(
            hit_test_wayland_csd(120.0, 14.0, lw, lh, true, WAYLAND_CSD_BORDER_PX, 28.0),
            WaylandCsdHit::Move
        );
        assert_eq!(
            hit_test_wayland_csd(120.0, 140.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::None
        );
        // Non-resizable disables border resize edges while keeping titlebar Move.
        assert_eq!(
            hit_test_wayland_csd(2.0, 2.0, lw, lh, false, 6.0, 28.0),
            WaylandCsdHit::Move
        );
        assert_eq!(
            hit_test_wayland_csd(2.0, 298.0, lw, lh, false, 6.0, 28.0),
            WaylandCsdHit::None
        );
        // Tiny window where 2*border >= lw must still produce valid single/corner edges (never Left|Right).
        for (px, py) in [(1.0, 1.0), (7.0, 1.0), (1.0, 7.0), (7.0, 7.0)] {
            match hit_test_wayland_csd(px, py, 8.0, 8.0, true, 6.0, 28.0) {
                WaylandCsdHit::Resize(edge) => {
                    assert!(matches!(edge.wire_bits(), 1 | 2 | 4 | 5 | 6 | 8 | 9 | 10));
                }
                other => panic!("expected valid corner resize hit on tiny window, got {other:?}"),
            }
        }
        // Out-of-bounds / NaN / non-positive dimensions safely return None.
        assert_eq!(
            hit_test_wayland_csd(-1.0, 10.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::None
        );
        assert_eq!(
            hit_test_wayland_csd(f32::NAN, 10.0, lw, lh, true, 6.0, 28.0),
            WaylandCsdHit::None
        );
        assert_eq!(
            hit_test_wayland_csd(10.0, 10.0, 0.0, lh, true, 6.0, 28.0),
            WaylandCsdHit::None
        );
    }

    #[test]
    fn wayland_decoration_configure_and_live_csd_pointer_handlers_respect_maximized_and_serial() {
        thread_local! {
            static OPS: std::cell::RefCell<Vec<(usize, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn record_mf(
            proxy: Ptr,
            opcode: u32,
            _: *const c_void,
            _: u32,
            _: u32,
            _: ...
        ) -> Ptr {
            OPS.with(|v| v.borrow_mut().push((proxy as usize, opcode)));
            null_mut()
        }
        unsafe extern "C" fn dummy_destroy(_: Ptr) {}
        unsafe extern "C" fn dummy_add_listener(_: Ptr, _: *const *const c_void, _: Ptr) -> c_int {
            0
        }
        OPS.with(|v| v.borrow_mut().clear());

        let dummy_toplevel = 0x3100usize as Ptr;
        let dummy_seat = 0x3200usize as Ptr;
        let mut input = WlInputState::new_for_test(dummy_destroy, record_mf, dummy_add_listener);
        input.xdg_toplevel = dummy_toplevel;
        input.seat = dummy_seat;
        input.csd_resizable = true;
        input.logical_size = (400.0, 300.0);

        let mut xdg = WlXdgState {
            marshal_flags: record_mf,
            surface: null_mut(),
            compositor_ver: 4,
            input: &raw mut input,
            scale: 1.0,
            configured: false,
            configure_seq: 0,
            close_pending: false,
            pending_resize: None,
            bounds_logical: None,
            outputs: WaylandOutputTracker::default(),
            ext_bg_caps: 0,
            layer_configured: None,
            decoration: WaylandDecorationState::new(true, true),
        };

        // Compositor configures client_side (1) -> flips input.csd_active to true.
        unsafe { zxdg_toplevel_decoration_configure((&raw mut xdg).cast(), null_mut(), 1) };
        assert_eq!(
            xdg.decoration.effective(),
            WaylandDecorationMode::ClientSide
        );
        assert!(input.csd_active);

        // Zero serial must emit zero requests.
        input.px = 2.0;
        input.py = 2.0;
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 0, 1, 0x110, 1) };
        assert!(OPS.with(|v| v.borrow().is_empty()));

        // Valid serial at top-left border emits xdg_toplevel::resize (opcode 6).
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 71, 2, 0x110, 1) };
        // Alt+Left-click emits xdg_toplevel::move (opcode 5).
        input.px = 200.0;
        input.py = 150.0;
        input.mods.alt = true;
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 72, 3, 0x110, 1) };
        // Alt+Right-click emits xdg_toplevel::show_window_menu (opcode 4).
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 73, 4, 0x111, 1) };
        input.mods.alt = false;
        assert_eq!(
            OPS.with(|v| v.borrow().clone()),
            vec![
                (dummy_toplevel as usize, 6),
                (dummy_toplevel as usize, 5),
                (dummy_toplevel as usize, 4),
            ]
        );
        OPS.with(|v| v.borrow_mut().clear());

        // Maximized state (xdg_toplevel::state::maximized = 1) disables CSD border resize hits.
        let mut max_states: [u32; 1] = [1];
        let max_arr = WlArray {
            size: std::mem::size_of_val(&max_states),
            alloc: std::mem::size_of_val(&max_states),
            data: max_states.as_mut_ptr().cast(),
        };
        unsafe {
            xdg_toplevel_configure(
                (&raw mut xdg).cast(),
                null_mut(),
                1280,
                720,
                (&raw const max_arr).cast_mut().cast(),
            );
        }
        assert!(input.csd_maximized_or_fullscreen);
        input.px = 2.0;
        input.py = 2.0;
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 74, 5, 0x110, 1) };
        assert!(
            OPS.with(|v| v.borrow().is_empty()),
            "maximized toplevel must skip CSD border resize hit-testing"
        );

        // Fullscreen state (2) also disables CSD border resize hits even on 0x0 configure.
        let mut fs_states: [u32; 1] = [2];
        let fs_arr = WlArray {
            size: std::mem::size_of_val(&fs_states),
            alloc: std::mem::size_of_val(&fs_states),
            data: fs_states.as_mut_ptr().cast(),
        };
        unsafe {
            xdg_toplevel_configure(
                (&raw mut xdg).cast(),
                null_mut(),
                0,
                0,
                (&raw const fs_arr).cast_mut().cast(),
            );
        }
        assert!(input.csd_maximized_or_fullscreen);
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 75, 6, 0x110, 1) };
        assert!(OPS.with(|v| v.borrow().is_empty()));

        // Restored (activated = 4 only) re-enables CSD border resize hit-testing.
        let mut restored_states: [u32; 1] = [4];
        let restored_arr = WlArray {
            size: std::mem::size_of_val(&restored_states),
            alloc: std::mem::size_of_val(&restored_states),
            data: restored_states.as_mut_ptr().cast(),
        };
        unsafe {
            xdg_toplevel_configure(
                (&raw mut xdg).cast(),
                null_mut(),
                800,
                600,
                (&raw const restored_arr).cast_mut().cast(),
            );
        }
        assert!(!input.csd_maximized_or_fullscreen);
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 76, 7, 0x110, 1) };
        assert_eq!(
            OPS.with(|v| v.borrow().clone()),
            vec![(dummy_toplevel as usize, 6)]
        );
        OPS.with(|v| v.borrow_mut().clear());

        // Compositor configures server_side (2) -> flips input.csd_active to false (disables CSD).
        unsafe { zxdg_toplevel_decoration_configure((&raw mut xdg).cast(), null_mut(), 2) };
        assert_eq!(
            xdg.decoration.effective(),
            WaylandDecorationMode::ServerSide
        );
        assert!(!input.csd_active);
        unsafe { wl_ptr_button((&raw mut input).cast(), null_mut(), 77, 8, 0x110, 1) };
        assert!(OPS.with(|v| v.borrow().is_empty()));
    }

    #[test]
    fn wayland_output_tracker_handles_mixed_outputs_enter_leave_and_hotplug() {
        let mut tracker = WaylandOutputTracker::default();
        let out_1x = 0x1001usize;
        let out_2x = 0x2002usize;
        let out_hotplug = 0x3003usize;

        // Register two outputs: 1x@60Hz (1920x1080) and 2x@144Hz (3840x2160).
        tracker.register(10, out_1x);
        tracker.register(20, out_2x);
        tracker.update_mode(out_1x, (1920, 1080), Some(60.0));
        tracker.update_scale(out_1x, 1);
        tracker.update_mode(out_2x, (3840, 2160), Some(144.0));
        tracker.update_scale(out_2x, 2);

        // Before wl_surface.enter, falls back deterministically to the first registered output
        // rather than letting whichever output reported last clobber it.
        assert_eq!(tracker.effective_scale(), 1);
        assert_eq!(tracker.effective_refresh_hz(), 60.0);
        assert_eq!(tracker.effective_phys(), Some((1920, 1080)));

        // Surface enters 1x@60Hz output.
        tracker.on_surface_enter(out_1x);
        assert_eq!(tracker.effective_scale(), 1);
        assert_eq!(tracker.effective_refresh_hz(), 60.0);

        // Surface spans both 1x@60Hz and 2x@144Hz -> max scale & max refresh win.
        tracker.on_surface_enter(out_2x);
        assert_eq!(tracker.effective_scale(), 2);
        assert_eq!(tracker.effective_refresh_hz(), 144.0);
        assert_eq!(tracker.effective_phys(), Some((3840, 2160)));
        assert_eq!(tracker.take_scale_dirty(), Some(2));

        // Leaving 2x@144Hz drops back to 1x@60Hz cleanly.
        tracker.on_surface_leave(out_2x);
        assert_eq!(tracker.effective_scale(), 1);
        assert_eq!(tracker.effective_refresh_hz(), 60.0);
        assert_eq!(tracker.effective_phys(), Some((1920, 1080)));
        assert_eq!(tracker.take_scale_dirty(), Some(1));

        // Hotplug a 3x@240Hz output, enter it, then remove it via global_remove.
        tracker.register(30, out_hotplug);
        tracker.update_mode(out_hotplug, (5120, 2880), Some(240.0));
        tracker.update_scale(out_hotplug, 3);
        tracker.on_surface_enter(out_hotplug);
        assert_eq!(tracker.effective_scale(), 3);
        assert_eq!(tracker.effective_refresh_hz(), 240.0);
        assert_eq!(tracker.take_scale_dirty(), Some(3));

        // Unplugging the hotplugged output removes it from active membership and restores 1x@60Hz.
        tracker.remove_by_global_name(30);
        assert_eq!(tracker.effective_scale(), 1);
        assert_eq!(tracker.effective_refresh_hz(), 60.0);
        assert_eq!(tracker.take_scale_dirty(), Some(1));

        // Moving to 2x@144Hz and then leaving the last active output (e.g. window hidden or
        // moving between monitors) must retain 2x@144Hz instead of rescaling back to out_1x.
        tracker.on_surface_enter(out_2x);
        tracker.on_surface_leave(out_1x);
        assert_eq!(tracker.effective_scale(), 2);
        assert_eq!(tracker.effective_refresh_hz(), 144.0);
        assert_eq!(tracker.take_scale_dirty(), Some(2));
        tracker.on_surface_leave(out_2x);
        assert_eq!(tracker.effective_scale(), 2);
        assert_eq!(tracker.effective_refresh_hz(), 144.0);
        assert_eq!(tracker.effective_phys(), Some((3840, 2160)));
        assert_eq!(tracker.take_scale_dirty(), None);
    }

    #[test]
    fn wayland_hotplug_attaches_output_listener_immediately_in_registry_global() {
        use std::cell::RefCell;

        thread_local! {
            static ATTACHED: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn mock_marshal_flags(
            _proxy: Ptr,
            _opcode: u32,
            _interface: *const c_void,
            _version: u32,
            _flags: u32,
            _: ...
        ) -> Ptr {
            0x7777usize as Ptr
        }
        unsafe extern "C" fn mock_proxy_destroy(_: Ptr) {}
        unsafe extern "C" fn mock_add_listener(
            proxy: Ptr,
            _listener: *const *const c_void,
            data: Ptr,
        ) -> c_int {
            ATTACHED.with(|v| v.borrow_mut().push((proxy as usize, data as usize)));
            0
        }

        ATTACHED.with(|v| v.borrow_mut().clear());
        let mut xdg = WlXdgState {
            marshal_flags: mock_marshal_flags,
            surface: null_mut(),
            compositor_ver: 4,
            input: null_mut(),
            scale: 1.0,
            configured: false,
            configure_seq: 0,
            close_pending: false,
            pending_resize: None,
            bounds_logical: None,
            outputs: WaylandOutputTracker::default(),
            ext_bg_caps: 0,
            layer_configured: None,
            decoration: WaylandDecorationState::new(false, false),
        };
        let iface_name = c"wl_output".as_ptr();
        let mut reg = WlRegState {
            marshal_flags: mock_marshal_flags,
            proxy_destroy: mock_proxy_destroy,
            proxy_add_listener: mock_add_listener,
            proxy_set_queue: None,
            queue: null_mut(),
            xdg_state: &raw mut xdg,
            want_subcompositor: false,
            want_nested: false,
            discovery_done: true,
            added_outputs: Vec::new(),
            removed_names: Vec::new(),
            compositor_iface: null(),
            shm_iface: null(),
            subcompositor_iface: null(),
            seat_iface: null(),
            output_iface: (&raw const iface_name).cast(),
            compositor: null_mut(),
            compositor_ver: 4,
            shm: null_mut(),
            subcompositor: null_mut(),
            seat: null_mut(),
            seat_ver: 1,
            outputs: Vec::new(),
            cursor_manager: null_mut(),
            data_manager: null_mut(),
            data_version: 0,
            xdg_version: 1,
            xdg_wm_base: null_mut(),
            xdg_decoration_mgr: null_mut(),
            clap_embed: null_mut(),
            zxdg_importer: null_mut(),
            xdg_activation: null_mut(),
            ext_bg_mgr: null_mut(),
            kde_blur_mgr: null_mut(),
            viewporter: null_mut(),
            frac_mgr: null_mut(),
            layer_shell: null_mut(),
            layer_shell_ver: 0,
            xdg_output_mgr: null_mut(),
            xdg_output_mgr_ver: 0,
            text_input_mgr: null_mut(),
        };

        // Announce hotplugged wl_output after discovery_done = true.
        unsafe {
            wl_registry_global(
                (&raw mut reg).cast(),
                0x9999usize as Ptr,
                42,
                c"wl_output".as_ptr(),
                4,
            );
        }
        // Listener MUST be attached immediately before sweep_removed_globals runs.
        let attached = ATTACHED.with(|v| v.borrow().clone());
        assert_eq!(attached.len(), 1);
        assert_eq!(attached[0].0, 0x7777usize);
        let entry_ptr = attached[0].1 as Ptr;

        // Dispatching mode/scale immediately updates tracker without waiting for sweep.
        unsafe {
            wl_out_mode(entry_ptr, 0x7777usize as Ptr, 1, 3840, 2160, 144_000);
            wl_out_scale(entry_ptr, 0x7777usize as Ptr, 2);
            wl_surface_enter((&raw mut xdg).cast(), null_mut(), 0x7777usize as Ptr);
        }
        assert_eq!(xdg.outputs.effective_scale(), 2);
        assert_eq!(xdg.outputs.effective_refresh_hz(), 144.0);
        assert_eq!(xdg.outputs.effective_phys(), Some((3840, 2160)));

        // Clean up boxed WlOutputEntry via global_remove path.
        unsafe { wl_registry_global_remove((&raw mut reg).cast(), 0x9999usize as Ptr, 42) };
        assert!(reg.added_outputs.is_empty());
        assert!(reg.removed_names.is_empty());
    }
}
