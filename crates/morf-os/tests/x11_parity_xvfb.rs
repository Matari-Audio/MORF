//! Empirical live X11/Xvfb protocol parity integration tests.
//!
//! Proves on a real Xvfb server:
//! 1. `NativeWindow::set_min_size(Some((320, 240)))` publishes ICCCM `WM_NORMAL_HINTS` with
//!    `PMinSize`, `min_width = 320`, `min_height = 240`, and `set_min_size(None)` clears `PMinSize`.
//! 2. `NativeWindow::present_rgba8` renders via MIT-SHM (with `XPutImage` fallback) cleanly across
//!    initial size and after resize reallocation.
//! 3. Live X11 `KeyPress`/`KeyRelease` events route through `Xutf8LookupString` into
//!    `NativeEvent::KeyDown`/`NativeEvent::KeyUp` with text, and IME hooks (`set_ime_cursor_rect`,
//!    `poll_ime_events`) operate cleanly on a live X11 window.

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use morf_os::{
    LogicalRect, NativeEvent, NativeImeEvent, NativeKey, NativeWindow, ParentWindow,
    RawSurfaceHandle,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt, EventMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask,
    KeyPressEvent,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const P_MIN_SIZE: u32 = 1 << 4;

#[test]
fn embedded_child_advertises_mapping_and_accepts_host_focus() {
    use x11rb::protocol::xproto::ClientMessageEvent;
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let (conn, screen) = RustConnection::connect(None).unwrap();
    let parent = conn.generate_id().unwrap();
    conn.create_window(
        0,
        parent,
        conn.setup().roots[screen].root,
        0,
        0,
        300,
        200,
        0,
        x11rb::protocol::xproto::WindowClass::INPUT_OUTPUT,
        0,
        &Default::default(),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(parent).unwrap().check().unwrap();
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let info = atom(b"_XEMBED_INFO");
    let protocol = atom(b"_XEMBED");
    let mut child = NativeWindow::open(ParentWindow::X11(parent), 160, 90, "Child").unwrap();
    let Some(RawSurfaceHandle::Xlib { window, .. }) = child.raw_surface_handle() else {
        panic!("expected Xlib child");
    };
    let xid = window as u32;
    let flags = || {
        let reply = conn
            .get_property(false, xid, info, info, 0, 2)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(reply.type_, info);
        reply.value32().unwrap().collect::<Vec<_>>()
    };
    assert_eq!(flags(), [0, 1]);
    child.set_visible(false);
    assert_eq!(flags(), [0, 0]);
    child.set_visible(true);
    assert_eq!(flags(), [0, 1]);
    assert!(child.set_keyboard_focus(true));
    assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, xid);
    assert!(!child.set_keyboard_focus(false));
    assert_eq!(
        conn.get_input_focus().unwrap().reply().unwrap().focus,
        parent
    );
    conn.change_window_attributes(
        parent,
        &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
            .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
    )
    .unwrap()
    .check()
    .unwrap();
    child.forward_key_to_parent(NativeKey::Space, Default::default(), true);
    child.forward_key_to_parent(NativeKey::Space, Default::default(), false);
    let Some(x11rb::protocol::Event::KeyPress(press)) = conn.poll_for_event().unwrap() else {
        panic!("missing host key press");
    };
    let Some(x11rb::protocol::Event::KeyRelease(release)) = conn.poll_for_event().unwrap() else {
        panic!("missing host key release");
    };
    assert_eq!(press.event, parent);
    assert_eq!(press.detail, release.detail);
    let send = |data: [u32; 5]| {
        let msg = ClientMessageEvent::new(32, xid, protocol, data);
        conn.send_event(false, xid, EventMask::NO_EVENT, msg)
            .unwrap()
            .check()
            .unwrap();
    };
    send([0, 0, 0, parent, 0]);
    let mut events = vec![];
    child.poll_events(&mut events);
    assert!(child.set_keyboard_focus(true));
    conn.sync().unwrap();
    let Some(x11rb::protocol::Event::ClientMessage(request)) = conn.poll_for_event().unwrap()
    else {
        panic!("missing XEMBED_REQUEST_FOCUS");
    };
    assert_eq!(request.type_, protocol);
    assert_eq!(request.data.as_data32()[1], 3);
    assert_eq!(
        conn.get_input_focus().unwrap().reply().unwrap().focus,
        parent
    );
    child.set_visible(false);
    assert_eq!(flags(), [0, 0]);
    child.set_visible(true);
    assert_eq!(flags(), [0, 1]);
    events.clear();
    send([0, 4, 0, 0, 0]);
    send([0, 5, 0, 0, 0]);
    child.poll_events(&mut events);
    let changes: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            NativeEvent::FocusChanged(value) => Some(*value),
            _ => None,
        })
        .collect();
    assert_eq!(changes, [true, false]);
}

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
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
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
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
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
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let (mut win, xid) = open_x11_window(320, 200, "MORF X11 Keys IME Xvfb");
    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = conn.setup().roots[screen_num].root;

    // Exercise IME cursor rect & polling on a live X11 window.
    win.set_ime_cursor_rect(Some(LogicalRect::new(24.0, 48.0, 12.0, 18.0)));
    let mut ime = Vec::<NativeImeEvent>::new();
    win.poll_ime_events(&mut ime);
    assert!(ime.is_empty());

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
