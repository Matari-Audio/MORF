//! Layer 2 (Linux X11): live Xvfb dead-key compose test (`dead_acute` + `e` -> `é`).
//!
//! Runs in its own integration test binary so `common::ensure_xvfb()` starts an isolated private
//! Xvfb display whose XKB layout (`us(intl)`) never affects other X11 test binaries.
#![cfg(target_os = "linux")]

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use morf_os::{NativeEvent, NativeImeEvent, NativeWindow, ParentWindow, RawSurfaceHandle};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt, EventMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask, KeyPressEvent,
};
use x11rb::rust_connection::RustConnection;

const XK_DEAD_ACUTE: u32 = 0xfe51;
const XK_E: u32 = 0x0065;

fn require_xkb_compose_test() -> bool {
    std::env::var("MORF_REQUIRE_XKB_COMPOSE_TEST")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn find_keycode_for_keysym(conn: &RustConnection, target_keysym: u32) -> Option<(u8, KeyButMask)> {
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
    // Check unshifted column first (level 0), then shifted column (level 1).
    for (col, mask) in [(0usize, KeyButMask::default()), (1usize, KeyButMask::SHIFT)] {
        if col >= per {
            continue;
        }
        for (idx, chunk) in mapping.keysyms.chunks(per).enumerate() {
            if chunk.get(col).copied() == Some(target_keysym) {
                return min_kc.checked_add(idx as u8).map(|kc| (kc, mask));
            }
        }
    }
    None
}

fn send_key_tap(
    conn: &RustConnection,
    root: u32,
    xid: u32,
    keycode: u8,
    state: KeyButMask,
    time_base: u32,
) {
    let press = KeyPressEvent {
        response_type: KEY_PRESS_EVENT,
        detail: keycode,
        sequence: 0,
        time: time_base,
        root,
        event: xid,
        child: 0,
        root_x: 16,
        root_y: 16,
        event_x: 16,
        event_y: 16,
        state,
        same_screen: true,
    };
    let mut release = press;
    release.response_type = KEY_RELEASE_EVENT;
    release.time = time_base.wrapping_add(1);
    conn.send_event(false, xid, EventMask::KEY_PRESS, press)
        .expect("send X11 KeyPress");
    conn.send_event(false, xid, EventMask::KEY_RELEASE, release)
        .expect("send X11 KeyRelease");
    conn.flush().expect("flush X11 send_event");
}

#[test]
fn x11_dead_key_compose_produces_accented_e_on_us_intl_xvfb() {
    if !common::ensure_xvfb() {
        assert!(
            !require_xkb_compose_test(),
            "MORF_REQUIRE_XKB_COMPOSE_TEST=1 is set, but Xvfb is unavailable"
        );
        // anti-slop:allow-silent-return X11 compose test requires Xvfb
        return;
    }

    let display = std::env::var("DISPLAY").expect("DISPLAY set by ensure_xvfb");
    let setxkb = match Command::new("setxkbmap")
        .args(["-display", &display, "-layout", "us", "-variant", "intl"])
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            assert!(
                !require_xkb_compose_test(),
                "MORF_REQUIRE_XKB_COMPOSE_TEST=1 is set, but `setxkbmap` is not installed"
            );
            // anti-slop:allow-silent-return setxkbmap not installed locally
            return;
        }
        Err(err) => panic!("failed to run setxkbmap: {err}"),
    };
    assert!(
        setxkb.status.success(),
        "setxkbmap -layout us -variant intl failed: {}",
        String::from_utf8_lossy(&setxkb.stderr)
    );

    let mut win = NativeWindow::open(
        ParentWindow::X11(0),
        320,
        200,
        "MORF X11 Dead-Key Compose Xvfb",
    )
    .expect("open X11 window");
    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };
    let xid = window as u32;

    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = conn.setup().roots[screen_num].root;

    let (kc_dead_acute, dead_mods) = find_keycode_for_keysym(&conn, XK_DEAD_ACUTE)
        .expect("us(intl) XKB layout must expose XK_dead_acute (0xfe51)");
    let (kc_e, e_mods) =
        find_keycode_for_keysym(&conn, XK_E).expect("us(intl) XKB layout must expose XK_e");

    // Inject dead_acute followed by 'e' -> must compose to 'é' ("\u{00E9}").
    send_key_tap(&conn, root, xid, kc_dead_acute, dead_mods, 10);
    send_key_tap(&conn, root, xid, kc_e, e_mods, 20);

    let mut events = Vec::new();
    let mut ime_events = Vec::new();
    let mut saw_composed_e_acute = false;
    let mut observed = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline && !saw_composed_e_acute {
        win.poll_events(&mut events);
        win.poll_ime_events(&mut ime_events);
        for ev in events.drain(..) {
            if matches!(&ev, NativeEvent::KeyDown { text, .. } if text == "\u{00E9}")
                || matches!(&ev, NativeEvent::Ime(NativeImeEvent::Commit(text)) if text == "\u{00E9}")
            {
                saw_composed_e_acute = true;
            }
            observed.push(format!("{ev:?}"));
        }
        for ime in ime_events.drain(..) {
            if matches!(&ime, NativeImeEvent::Commit(text) if text == "\u{00E9}") {
                saw_composed_e_acute = true;
            }
            observed.push(format!("IME:{ime:?}"));
        }
        if !saw_composed_e_acute {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    assert!(
        saw_composed_e_acute,
        "dead_acute + e on us(intl) Xvfb must compose to 'é' (U+00E9); observed events: {observed:?}"
    );
    win.close();
}
