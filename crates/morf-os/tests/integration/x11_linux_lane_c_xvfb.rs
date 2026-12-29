//! Live X11/Xvfb integration tests for Linux Lane C:
//! - G05: Checked XCB parent open/destroy without crashing when the host parent is destroyed
//!   concurrently or before `NativeWindow` teardown (and without mutating `XSetErrorHandler`).
//! - G15b: Embedded X11 DPI discovery (`_XSETTINGS_SETTINGS` -> `RESOURCE_MANAGER` -> `1.0`)
//!   while respecting explicit `set_host_scale_override` in `ScaleState`.
//! - G15: `override_redirect` popup windows without taking active `XGrabPointer`.

#![cfg(target_os = "linux")]
#![deny(unsafe_code)]

use crate::common;

use morf_os::{NativeWindow, ParentWindow, RawSurfaceHandle, WindowError, WindowOpenOptions};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt, CreateWindowAux, EventMask, GrabMode, GrabStatus, PropMode,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

fn create_mapped_parent(conn: &RustConnection, screen_num: usize, w: u16, h: u16) -> u32 {
    let root = conn.setup().roots[screen_num].root;
    let wid = conn.generate_id().expect("generate parent xid");
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        wid,
        root,
        0,
        0,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .expect("create parent");
    conn.map_window(wid).expect("map parent");
    conn.sync().expect("sync parent");
    wid
}

fn encode_xsettings_le_int(name: &str, value: i32) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[b'l', 0, 0, 0]);
    buf.extend_from_slice(&1u32.to_le_bytes()); // serial
    buf.extend_from_slice(&1u32.to_le_bytes()); // n_settings = 1
    buf.push(0); // XSETTINGS_TYPE_INT
    buf.push(0);
    buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
    buf.extend_from_slice(name.as_bytes());
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
    buf.extend_from_slice(&0u32.to_le_bytes()); // last-change-serial
    buf.extend_from_slice(&value.to_le_bytes());
    buf
}

#[test]
fn x11_embedded_parent_destroyed_before_and_during_teardown_never_crashes() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (host, screen_num) = RustConnection::connect(None).expect("connect x11rb");

    // 1. Open against a live parent, then destroy the parent BEFORE dropping `NativeWindow`.
    let parent = create_mapped_parent(&host, screen_num, 320, 240);
    let mut win = NativeWindow::open(ParentWindow::X11(parent), 320, 240, "G05 Live Parent")
        .expect("open embedded X11 window");
    let mut evs = Vec::new();
    win.poll_events(&mut evs);

    // Host destroys the parent window abruptly (simulating DAW closing plugin container first).
    host.destroy_window(parent).expect("destroy parent");
    host.sync().expect("sync destroy parent");
    // Drop without pumping DestroyNotify first: `destroy()` must swallow `BadWindow` via XCB.
    drop(win);

    // 2. Opening against an already-destroyed parent XID returns Err cleanly (never exit(1)).
    let err = NativeWindow::open(ParentWindow::X11(parent), 320, 240, "G05 Dead Parent")
        .expect_err("opening against destroyed parent must fail cleanly");
    assert_eq!(err, WindowError::WindowCreateFailed);

    // 3. Repeated open + host-side parent destruction before/during teardown never crashes.
    for i in 0..8 {
        let p = create_mapped_parent(&host, screen_num, 240, 180);
        if i % 2 == 0 {
            // Destroy parent before open on even iterations.
            let _ = host.destroy_window(p);
            let _ = host.sync();
            let err = NativeWindow::open(ParentWindow::X11(p), 240, 180, "G05 Pre-Dead")
                .expect_err("destroyed parent must fail cleanly");
            assert_eq!(err, WindowError::WindowCreateFailed);
        } else {
            // Open against live parent, destroy parent on a separate connection, mutate bg, then drop.
            let mut w =
                NativeWindow::open(ParentWindow::X11(p), 240, 180, "G05 Destroy-Before-Drop")
                    .expect("open against live parent");
            let (killer, _) = RustConnection::connect(None).expect("connect killer");
            let handle = std::thread::spawn(move || {
                let _ = killer.destroy_window(p);
                let _ = killer.sync();
            });
            let _ = handle.join();
            w.set_background_color([16, 20, 24, 255]);
            drop(w);
        }
    }
}

#[test]
fn x11_embedded_dpi_discovers_xsettings_and_xft_and_respects_host_override() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (host, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = host.setup().roots[screen_num].root;

    let sel_atom = host
        .intern_atom(false, format!("_XSETTINGS_S{screen_num}").as_bytes())
        .expect("intern _XSETTINGS_S")
        .reply()
        .expect("reply _XSETTINGS_S")
        .atom;
    let settings_atom = host
        .intern_atom(false, b"_XSETTINGS_SETTINGS")
        .expect("intern _XSETTINGS_SETTINGS")
        .reply()
        .expect("reply _XSETTINGS_SETTINGS")
        .atom;
    let rm_atom = u32::from(AtomEnum::RESOURCE_MANAGER);

    // Save prior RESOURCE_MANAGER so we restore clean server state on exit.
    let prior_rm = host
        .get_property(false, root, rm_atom, AtomEnum::STRING, 0, 16384)
        .ok()
        .and_then(|c| c.reply().ok())
        .filter(|r| r.format == 8 && !r.value.is_empty())
        .map(|r| r.value);

    // Publish `_XSETTINGS_SETTINGS` (Gdk/UnscaledDPI = 144 DPI = 1.5x) on a selection owner window.
    let owner = create_mapped_parent(&host, screen_num, 1, 1);
    let payload = encode_xsettings_le_int("Gdk/UnscaledDPI", 144 * 1024);
    host.change_property8(
        PropMode::REPLACE,
        owner,
        settings_atom,
        settings_atom,
        &payload,
    )
    .expect("set _XSETTINGS_SETTINGS");
    host.set_selection_owner(owner, sel_atom, x11rb::CURRENT_TIME)
        .expect("own _XSETTINGS_S");
    host.sync().expect("sync xsettings");

    let parent = create_mapped_parent(&host, screen_num, 300, 200);
    let mut embedded = NativeWindow::open(ParentWindow::X11(parent), 300, 200, "G15b XSETTINGS")
        .expect("open embedded window with XSETTINGS");
    assert!(
        (embedded.scale_factor() - 1.5).abs() < 1e-4,
        "embedded X11 window must discover 1.5x from _XSETTINGS_SETTINGS, got {}",
        embedded.scale_factor()
    );

    // Explicit host scale override must supersede OS DPI, and clearing restores 1.5x.
    embedded.set_host_scale_override(Some(2.25));
    assert!((embedded.scale_factor() - 2.25).abs() < 1e-4);
    embedded.set_host_scale_override(None);
    assert!((embedded.scale_factor() - 1.5).abs() < 1e-4);
    drop(embedded);

    // Clear `_XSETTINGS_S{screen}` owner and set `RESOURCE_MANAGER` (`Xft.dpi: 192` -> 2.0x).
    host.set_selection_owner(x11rb::NONE, sel_atom, x11rb::CURRENT_TIME)
        .expect("clear _XSETTINGS_S");
    host.change_property8(
        PropMode::REPLACE,
        root,
        rm_atom,
        AtomEnum::STRING,
        b"Xft.dpi:\t192\n",
    )
    .expect("set RESOURCE_MANAGER");
    host.sync().expect("sync rm");

    let embedded_rm = NativeWindow::open(ParentWindow::X11(parent), 300, 200, "G15b Xft.dpi")
        .expect("open embedded window with RESOURCE_MANAGER");
    assert!(
        (embedded_rm.scale_factor() - 2.0).abs() < 1e-4,
        "embedded X11 window must fall back to RESOURCE_MANAGER Xft.dpi=192 (2.0x), got {}",
        embedded_rm.scale_factor()
    );
    drop(embedded_rm);

    // Restore server properties cleanly.
    if let Some(prev) = prior_rm {
        let _ = host.change_property8(PropMode::REPLACE, root, rm_atom, AtomEnum::STRING, &prev);
    } else {
        let _ = host.delete_property(root, rm_atom);
    }
    let _ = host.destroy_window(owner);
    let _ = host.destroy_window(parent);
    let _ = host.sync();
}

#[test]
fn x11_override_redirect_popup_sets_attribute_without_pointer_grab() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let opts = WindowOpenOptions {
        override_redirect: true,
        resizable: false,
        maximizable: false,
        ..WindowOpenOptions::default()
    };
    let win = NativeWindow::open_with_options(
        ParentWindow::X11(0),
        180,
        120,
        "G15 OverrideRedirect Popup",
        opts,
    )
    .expect("open override_redirect popup");
    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };

    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let attrs = conn
        .get_window_attributes(window as u32)
        .expect("get_window_attributes")
        .reply()
        .expect("attrs reply");
    assert!(
        attrs.override_redirect,
        "popup window must have override_redirect=true"
    );

    // Prove no active XGrabPointer is held: an independent client can grab and release immediately.
    let root = conn.setup().roots[screen_num].root;
    let grab = conn
        .grab_pointer(
            false,
            root,
            EventMask::NO_EVENT,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x11rb::CURRENT_TIME,
        )
        .expect("grab_pointer probe")
        .reply()
        .expect("grab_pointer reply");
    assert_eq!(
        grab.status,
        GrabStatus::SUCCESS,
        "override_redirect popup must NEVER hold an active XGrabPointer"
    );
    let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
    let _ = conn.sync();
    drop(win);
}
