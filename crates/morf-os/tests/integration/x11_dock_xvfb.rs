//! Empirical live X11/Xvfb native desktop edge docking integration test.
//!
//! Proves on a real X11/Xvfb/XWayland server:
//! 1. When `_NET_SUPPORTED` lacks `_NET_WM_STRUT_PARTIAL` (bare Xvfb or rootless XWayland),
//!    `NativeWindow::open_with_options` reports `is_dock_reserved() == false` and sets
//!    `USPosition | PPosition` on `WM_NORMAL_HINTS` while still honoring live `set_dock_thickness`.
//! 2. When `_NET_SUPPORTED` advertises `_NET_WM_STRUT_PARTIAL` (EWMH WM or seeded bare Xvfb),
//!    `NativeWindow::open_with_options` sets `_NET_WM_WINDOW_TYPE_DOCK`, `_NET_WM_STRUT_PARTIAL`,
//!    and `_NET_WM_STRUT`, reports `is_dock_reserved() == true`, and updates thickness live.
//! 3. Thickness below `MIN_DOCK_THICKNESS_PX` (`100`) clamps cleanly to `100` logical points.

#![cfg(target_os = "linux")]
#![deny(unsafe_code)]

use crate::common;

use morf_os::{
    DockEdge, DockOptions, NativeWindow, ParentWindow, RawSurfaceHandle, WindowOpenOptions,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

fn intern(conn: &RustConnection, name: &[u8]) -> u32 {
    conn.intern_atom(false, name)
        .expect("intern_atom")
        .reply()
        .expect("intern reply")
        .atom
}

fn read_u32_prop(conn: &RustConnection, win: u32, prop: u32, ty: AtomEnum) -> Vec<u32> {
    let reply = conn
        .get_property(false, win, prop, ty, 0, 4096)
        .expect("get_property")
        .reply()
        .expect("get_property reply");
    reply.value32().map(Iterator::collect).unwrap_or_default()
}

fn scaled_px(logical_pt: u32, scale: f64) -> u32 {
    (f64::from(logical_pt) * scale).round().max(1.0) as u32
}

fn assert_unreserved_fallback_dock(conn: &RustConnection, has_wm: bool) {
    let opts = WindowOpenOptions {
        dock: Some(DockOptions::new(DockEdge::Left, 160, None)),
        ..WindowOpenOptions::default()
    };
    let mut win = NativeWindow::open_with_options(
        ParentWindow::X11(0),
        640,
        480,
        "MORF X11 Fallback Dock",
        opts,
    )
    .expect("open fallback docked X11 window");

    assert!(
        !win.is_dock_reserved(),
        "X11 server without _NET_WM_STRUT_PARTIAL in _NET_SUPPORTED must report is_dock_reserved() == false"
    );
    assert_eq!(win.dock_edge(), Some(DockEdge::Left));
    let scale = win.scale_factor();
    let w160 = scaled_px(160, scale);
    let w220 = scaled_px(220, scale);
    let w100 = scaled_px(100, scale);
    assert_eq!(win.size().0, w160);

    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };
    let xid = window as u32;

    // WM_NORMAL_HINTS (atom 40) must carry USPosition | PPosition ((1 << 0) | (1 << 2) == 5).
    let normal_hints = read_u32_prop(
        conn,
        xid,
        u32::from(AtomEnum::WM_NORMAL_HINTS),
        AtomEnum::WM_SIZE_HINTS,
    );
    assert!(
        !normal_hints.is_empty() && (normal_hints[0] & 0x5) == 0x5,
        "unreserved fallback strip must set USPosition | PPosition in WM_NORMAL_HINTS, got {normal_hints:?}"
    );

    let h = win.size().1;
    win.set_dock_thickness(220);
    assert_eq!(win.size(), (w220, h));

    let tol = u32::from(has_wm);
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut width_after = 0u32;
    while std::time::Instant::now() < deadline {
        win.poll_events(&mut events);
        width_after = u32::from(
            conn.get_geometry(xid)
                .expect("win geom")
                .reply()
                .expect("win geom reply")
                .width,
        );
        if width_after.abs_diff(w220) <= tol {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        width_after.abs_diff(w220) <= tol,
        "expected fallback X11 geometry width {w220} (±{tol}), got {width_after}"
    );
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, morf_os::NativeEvent::Resize(w, eh) if *w == w220 && *eh == h)),
        "live set_dock_thickness(220) must emit NativeEvent::Resize({w220}, {h}), got {events:?}"
    );

    win.set_dock_thickness(40);
    assert_eq!(win.size().0, w100);
    win.close();
}

fn assert_reserved_ewmh_dock(conn: &RustConnection, root: u32, has_wm: bool) {
    let opts = WindowOpenOptions {
        dock: Some(DockOptions::new(DockEdge::Left, 160, None)),
        ..WindowOpenOptions::default()
    };
    let mut win =
        NativeWindow::open_with_options(ParentWindow::X11(0), 640, 480, "MORF X11 Dock Xvfb", opts)
            .expect("open docked X11 window");

    assert!(
        win.is_dock_reserved(),
        "outer Left edge with _NET_WM_STRUT_PARTIAL must reserve dock strut"
    );
    assert_eq!(win.dock_edge(), Some(DockEdge::Left));
    let scale = win.scale_factor();
    let w160 = scaled_px(160, scale);
    let w220 = scaled_px(220, scale);
    let w100 = scaled_px(100, scale);
    assert_eq!(win.size().0, w160);

    let Some(RawSurfaceHandle::Xlib { window, .. }) = win.raw_surface_handle() else {
        panic!("expected Xlib RawSurfaceHandle");
    };
    let xid = window as u32;

    let root_geom = conn
        .get_geometry(root)
        .expect("root geom")
        .reply()
        .expect("root geom reply");
    let root_h = u32::from(root_geom.height);
    let mon_h = win.size().1;

    let atom_wm_type = intern(conn, b"_NET_WM_WINDOW_TYPE");
    let atom_dock = intern(conn, b"_NET_WM_WINDOW_TYPE_DOCK");
    let atom_partial = intern(conn, b"_NET_WM_STRUT_PARTIAL");
    let atom_strut = intern(conn, b"_NET_WM_STRUT");

    let wm_type = read_u32_prop(conn, xid, atom_wm_type, AtomEnum::ATOM);
    assert!(
        wm_type.contains(&atom_dock),
        "expected _NET_WM_WINDOW_TYPE_DOCK, got {wm_type:?}"
    );

    let partial = read_u32_prop(conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial[0], w160);
    if mon_h == root_h {
        let strut = read_u32_prop(conn, xid, atom_strut, AtomEnum::CARDINAL);
        assert_eq!(strut, vec![w160, 0, 0, 0]);
    }

    win.set_dock_thickness(220);
    assert_eq!(win.size(), (w220, mon_h));

    let partial_after = read_u32_prop(conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial_after[0], w220);
    if mon_h == root_h {
        let strut_after = read_u32_prop(conn, xid, atom_strut, AtomEnum::CARDINAL);
        assert_eq!(strut_after, vec![w220, 0, 0, 0]);
    }

    let tol = u32::from(has_wm);
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut width_after = 0u32;
    while std::time::Instant::now() < deadline {
        win.poll_events(&mut events);
        width_after = u32::from(
            conn.get_geometry(xid)
                .expect("win geom 2")
                .reply()
                .expect("win geom 2 reply")
                .width,
        );
        if width_after.abs_diff(w220) <= tol {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        width_after.abs_diff(w220) <= tol,
        "expected X11 geometry width {w220} (±{tol}), got {width_after}"
    );
    assert!(
        events.iter().any(
            |ev| matches!(ev, morf_os::NativeEvent::Resize(w, h) if *w == w220 && *h == mon_h)
        ),
        "live set_dock_thickness(220) must emit NativeEvent::Resize({w220}, {mon_h}), got {events:?}"
    );

    win.set_dock_thickness(40);
    assert_eq!(win.size().0, w100);
    let partial_clamped = read_u32_prop(conn, xid, atom_partial, AtomEnum::CARDINAL);
    assert_eq!(partial_clamped[0], w100);

    win.close();
}

#[test]
fn x11_dock_sets_ewmh_type_and_struts_and_updates_thickness_live() {
    // anti-slop:allow-silent-return X11 integration test requires Xvfb or a live DISPLAY
    let Some(_x11) = common::x11_session() else {
        return;
    };
    let (conn, screen_num) = RustConnection::connect(None).expect("connect x11rb");
    let root = conn.setup().roots[screen_num].root;
    let atom_wm_check = intern(&conn, b"_NET_SUPPORTING_WM_CHECK");
    let atom_supported = intern(&conn, b"_NET_SUPPORTED");
    let atom_partial = intern(&conn, b"_NET_WM_STRUT_PARTIAL");

    let has_wm = !read_u32_prop(&conn, root, atom_wm_check, AtomEnum::WINDOW).is_empty();
    let supported = read_u32_prop(&conn, root, atom_supported, AtomEnum::ATOM);
    let wm_advertises_strut = supported.contains(&atom_partial);

    if wm_advertises_strut {
        assert_reserved_ewmh_dock(&conn, root, has_wm);
    } else {
        assert_unreserved_fallback_dock(&conn, has_wm);
        // On bare Xvfb (no live WM owning root properties), also seed _NET_SUPPORTED temporarily
        // to exercise full _NET_WM_STRUT_PARTIAL reservation end-to-end.
        if !has_wm && supported.is_empty() {
            conn.change_property32(
                PropMode::REPLACE,
                root,
                atom_supported,
                AtomEnum::ATOM,
                &[atom_partial],
            )
            .expect("seed _NET_SUPPORTED")
            .check()
            .expect("seed _NET_SUPPORTED check");
            conn.flush().expect("flush");
            assert_reserved_ewmh_dock(&conn, root, false);
            let _ = conn.delete_property(root, atom_supported);
            let _ = conn.flush();
        }
    }
}
