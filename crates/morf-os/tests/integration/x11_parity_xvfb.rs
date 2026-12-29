//! Empirical live X11/Xvfb protocol parity integration tests.
//!
//! Proves on a real Xvfb server:
//! 1. `NativeWindow::set_min_size(Some((320, 240)))` publishes ICCCM `WM_NORMAL_HINTS` with
//!    `PMinSize`, `min_width = 320`, `min_height = 240`, and `set_min_size(None)` clears `PMinSize`.
//! 2. `NativeWindow::present_rgba8` renders via MIT-SHM (with `XPutImage` fallback) cleanly across
//!    initial size and after resize reallocation.
//! 3. Live X11 `KeyPress`/`KeyRelease` events route through `Xutf8LookupString` into
//!    `NativeEvent::KeyDown`/`NativeEvent::KeyUp` with text, and IME hooks (`set_ime_cursor_rect`
//!    + unified `poll_events`) operate cleanly on a live X11 window.
//! 4. Reasoned reset X11 `FocusOut` invariant: `ButtonPress -> FocusOut -> ButtonRelease`
//!    completes a click without `PointerCancel`, whereas `ButtonPress -> UnmapNotify` emits
//!    `PointerCancel`.

#![cfg(target_os = "linux")]
#![deny(unsafe_code)]

use crate::common;

use morf_os::{
    LogicalRect, NativeButton, NativeEvent, NativeKey, NativeWindow, ParentWindow, RawSurfaceHandle,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ButtonPressEvent, ConnectionExt, EventMask,
    FOCUS_OUT_EVENT, FocusOutEvent, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask, KeyPressEvent,
    NotifyDetail, NotifyMode,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const P_MIN_SIZE: u32 = 1 << 4;

fn open_x11_window(w: u32, h: u32, title: &str) -> (NativeWindow, u32) {
    let win = NativeWindow::open(ParentWindow::X11(0), w, h, title).expect("open X11 window");
    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };
    (win, window as u32)
}

fn read_u32_prop(conn: &RustConnection, win: u32, prop: u32, ty: AtomEnum) -> Vec<u32> {
    let _ = conn.sync();
    let reply = conn
        .get_property(false, win, prop, ty, 0, 32)
        .expect("get_property")
        .reply()
        .expect("get_property reply");
    reply.value32().map(Iterator::collect).unwrap_or_default()
}

fn find_keycode_for_keysym(conn: &RustConnection, target_keysym: u32) -> Option<u8> {
    let setup = conn.setup();
    let min_kc = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .ok()?
        .reply()
        .ok()?;
    let per = usize::from(mapping.keysyms_per_keycode);
    if per == 0 {
        return None;
    }
    for (idx, chunk) in mapping.keysyms.chunks(per).enumerate() {
        if chunk.first().copied() == Some(target_keysym) {
            return min_kc.checked_add(idx as u8);
        }
    }
    None
}

#[test]
fn x11_set_min_size_publishes_and_clears_wm_normal_hints() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (mut win, xid) = open_x11_window(640, 480, "MORF X11 MinSize Xvfb");
    let (conn, _) = RustConnection::connect(None).expect("connect x11rb");

    win.set_min_size(Some((320, 240)));
    let hints = read_u32_prop(
        &conn,
        xid,
        u32::from(AtomEnum::WM_NORMAL_HINTS),
        AtomEnum::WM_SIZE_HINTS,
    );
    assert!(
        hints.len() >= 7,
        "expected ICCCM WM_NORMAL_HINTS (>=7 u32s), got {hints:?}",
    );
    assert_ne!(
        hints[0] & P_MIN_SIZE,
        0,
        "expected PMinSize flag set in {hints:?}"
    );
    assert_eq!(hints[5], 320, "expected min_width=320 in {hints:?}");
    assert_eq!(hints[6], 240, "expected min_height=240 in {hints:?}");

    win.set_min_size(None);
    let cleared = read_u32_prop(
        &conn,
        xid,
        u32::from(AtomEnum::WM_NORMAL_HINTS),
        AtomEnum::WM_SIZE_HINTS,
    );
    assert!(
        cleared.is_empty() || (cleared[0] & P_MIN_SIZE) == 0,
        "expected PMinSize flag cleared, got {cleared:?}",
    );
}

#[test]
fn x11_present_rgba8_succeeds_initial_and_after_resize() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (mut win, _) = open_x11_window(64, 64, "MORF X11 Present Xvfb");

    let frame_a = vec![0x7F_u8; 64 * 64 * 4];
    win.present_rgba8(64, 64, &frame_a)
        .expect("initial present_rgba8 should succeed via MIT-SHM or XPutImage");
    // Second present at the same dimensions exercises the reused SHM buffer fast path.
    win.present_rgba8(64, 64, &frame_a)
        .expect("repeated present_rgba8 at same dimensions should succeed");

    // Reallocate at different dimensions.
    win.resize(96, 48);
    let frame_b = vec![0x33_u8; 96 * 48 * 4];
    win.present_rgba8(96, 48, &frame_b)
        .expect("reallocated present_rgba8 after resize should succeed");
}

#[test]
fn x11_key_events_and_ime_hooks_work_on_live_window() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (mut win, xid) = open_x11_window(320, 200, "MORF X11 Keys IME Xvfb");
    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = conn.setup().roots[screen_num].root;

    // Exercise IME cursor rect & causal event polling on a live X11 window.
    win.set_ime_cursor_rect(Some(LogicalRect::new(24.0, 48.0, 12.0, 18.0)));
    let mut pre = Vec::new();
    win.poll_events(&mut pre);
    assert!(
        !pre.iter().any(|e| matches!(e, NativeEvent::Ime(_))),
        "no IME events expected before key input"
    );
    win.set_ime_cursor_rect(None);

    // Look up the X11 keycode for lowercase 'a' (keysym 0x0061) and inject Press + Release.
    let Some(kc_a) = find_keycode_for_keysym(&conn, 0x0061) else {
        return;
    };
    let press = KeyPressEvent {
        response_type: KEY_PRESS_EVENT,
        detail: kc_a,
        sequence: 0,
        time: 1,
        root,
        event: xid,
        child: 0,
        root_x: 10,
        root_y: 10,
        event_x: 10,
        event_y: 10,
        state: KeyButMask::default(),
        same_screen: true,
    };
    let mut release = press;
    release.response_type = KEY_RELEASE_EVENT;
    release.time = 2;

    conn.send_event(false, xid, EventMask::KEY_PRESS, press)
        .expect("send KeyPress");
    conn.send_event(false, xid, EventMask::KEY_RELEASE, release)
        .expect("send KeyRelease");
    conn.flush().expect("flush X11 send_event");

    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut saw_down = false;
    let mut saw_up = false;
    while std::time::Instant::now() < deadline && !(saw_down && saw_up) {
        win.poll_events(&mut events);
        for ev in events.drain(..) {
            match ev {
                NativeEvent::KeyDown {
                    key: NativeKey::Char('a'),
                    text,
                    ..
                } => {
                    assert_eq!(text, "a");
                    saw_down = true;
                }
                NativeEvent::KeyUp {
                    key: NativeKey::Char('a'),
                    ..
                } => {
                    saw_up = true;
                }
                _ => {}
            }
        }
        if !(saw_down && saw_up) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    assert!(
        saw_down,
        "expected KeyDown('a') with UTF-8 text from Xutf8LookupString"
    );
    assert!(saw_up, "expected KeyUp('a') from X11 window");
}

#[test]
fn x11_focus_out_preserves_mid_click_while_unmap_emits_pointer_cancel_on_xvfb() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (mut win, xid) = open_x11_window(320, 200, "MORF X11 FocusOut vs Unmap Xvfb");
    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = conn.setup().roots[screen_num].root;

    // Drain any initial map/expose/focus events.
    let mut events = Vec::new();
    std::thread::sleep(std::time::Duration::from_millis(20));
    win.poll_events(&mut events);
    events.clear();

    // 1. ButtonPress(1) -> FocusOut -> ButtonRelease(1): FocusOut MUST NOT emit PointerCancel.
    let press = ButtonPressEvent {
        response_type: BUTTON_PRESS_EVENT,
        detail: 1,
        sequence: 0,
        time: 100,
        root,
        event: xid,
        child: 0,
        root_x: 60,
        root_y: 40,
        event_x: 60,
        event_y: 40,
        state: KeyButMask::default(),
        same_screen: true,
    };
    let focus_out = FocusOutEvent {
        response_type: FOCUS_OUT_EVENT,
        detail: NotifyDetail::NONLINEAR,
        sequence: 0,
        event: xid,
        mode: NotifyMode::NORMAL,
    };
    let release = ButtonPressEvent {
        response_type: BUTTON_RELEASE_EVENT,
        time: 102,
        ..press
    };
    conn.send_event(false, xid, EventMask::BUTTON_PRESS, press)
        .expect("send ButtonPress");
    conn.send_event(false, xid, EventMask::FOCUS_CHANGE, focus_out)
        .expect("send FocusOut");
    conn.send_event(false, xid, EventMask::BUTTON_RELEASE, release)
        .expect("send ButtonRelease");
    conn.flush().expect("flush click + FocusOut");

    let mut collected = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        win.poll_events(&mut events);
        collected.append(&mut events);
        if collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerUp(NativeButton::Primary, ..)))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerDown(NativeButton::Primary, ..))),
        "expected PointerDown(Primary); got {collected:?}"
    );
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, NativeEvent::FocusChanged(false))),
        "expected FocusChanged(false); got {collected:?}"
    );
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerUp(NativeButton::Primary, ..))),
        "expected PointerUp(Primary) to complete click after FocusOut; got {collected:?}"
    );
    assert!(
        !collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerCancel)),
        "X11 FocusOut MUST NEVER emit PointerCancel mid-click; got {collected:?}"
    );

    // 2. ButtonPress(1) -> UnmapNotify: UnmapNotify MUST emit PointerCancel because Primary is held.
    collected.clear();
    let press2 = ButtonPressEvent { time: 200, ..press };
    conn.send_event(false, xid, EventMask::BUTTON_PRESS, press2)
        .expect("send second ButtonPress");
    conn.unmap_window(xid).expect("unmap X11 window");
    conn.flush().expect("flush press + unmap");

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        win.poll_events(&mut events);
        collected.append(&mut events);
        if collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerCancel))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerDown(NativeButton::Primary, ..))),
        "expected PointerDown(Primary) before unmap; got {collected:?}"
    );
    assert!(
        collected
            .iter()
            .any(|e| matches!(e, NativeEvent::PointerCancel)),
        "expected PointerCancel on UnmapNotify while Primary button is held; got {collected:?}"
    );
}
