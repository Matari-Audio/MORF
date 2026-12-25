#![forbid(unsafe_code)]
//! Integration tests for `PluginEditor` and `MorfEditor` native desktop edge docking.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use moose_core::editor::{Editor, for_test_params};
use moose_morf::{
    Backdrop, DockEdge, DockOptions, MorfEditor, ParentWindow, PluginEditor, WindowOpenOptions,
};
use moose_params::DynamicParams;
use morf::host::View;
use morf::prelude::{IntoEl, Ui, text};

#[derive(Default)]
struct DockView;
impl View for DockView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        text("DOCK").into_el()
    }
}

fn test_ctx() -> moose_core::editor::PluginContext {
    for_test_params(Arc::new(DynamicParams::<0>::new()))
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

#[test]
fn plugin_editor_docked_headless_reserves_and_updates_thickness_live() {
    let mut ed = PluginEditor::new("DockStrip", (960, 540), (640, 360), |_| DockView);
    assert!(!ed.is_dock_reserved());

    let closed = Arc::new(AtomicBool::new(false));
    let closed_cb = Arc::clone(&closed);
    let opened = ed.open_docked_headless(
        test_ctx(),
        "DockStrip",
        DockOptions::new(DockEdge::Top, 160, None),
        Some((0, 0, 1440, 900)),
        Arc::new(move || closed_cb.store(true, Ordering::Release)),
    );
    assert!(opened, "headless docked open must succeed");
    assert!(ed.is_open());
    assert!(ed.is_dock_reserved());
    assert_eq!(ed.size(), (1440, 160));

    ed.set_dock_thickness(220);
    assert!(
        wait_until(Duration::from_secs(2), || ed.size() == (1440, 220)),
        "expected live thickness resize to (1440, 220), got {:?}",
        ed.size(),
    );

    // Below MIN_DOCK_THICKNESS_PX (100) clamps cleanly to 100
    ed.set_dock_thickness(40);
    assert!(
        wait_until(Duration::from_secs(2), || ed.size() == (1440, 100)),
        "expected clamped thickness (1440, 100), got {:?}",
        ed.size(),
    );

    ed.close();
    assert!(!ed.is_open());
    assert!(!ed.is_dock_reserved());
}

#[test]
fn morf_editor_open_with_options_docks_and_resizes_thickness() {
    let opts = WindowOpenOptions {
        dock: Some(DockOptions::new(DockEdge::Right, 200, None)),
        ..WindowOpenOptions::default()
    };
    let mut ed = MorfEditor::open_with_options(
        ParentWindow::Headless,
        640,
        480,
        1.0,
        "RightDock",
        Backdrop::Opaque,
        opts,
        DockView,
    )
    .expect("open docked MorfEditor");

    assert!(ed.window().is_dock_reserved());
    assert_eq!(ed.window().dock_edge(), Some(DockEdge::Right));
    assert_eq!(ed.logical_size().0, 200);

    ed.window_mut().set_dock_thickness(260);
    let _ = ed.tick(1.0 / 60.0).expect("tick after dock resize");
    assert_eq!(ed.logical_size().0, 260);
    ed.close();
}

#[test]
fn morf_editor_resize_event_syncs_window_size_and_backdrop_toggles_clear_color() {
    let opts = WindowOpenOptions {
        dock: Some(DockOptions::new(DockEdge::Left, 180, None).with_namespace("panel-dock")),
        backdrop: Backdrop::Frosted,
        ..WindowOpenOptions::default()
    };
    let mut ed = MorfEditor::open_with_options(
        ParentWindow::Headless,
        400,
        300,
        1.5,
        "MORF — Side Panel (Left)",
        Backdrop::Frosted,
        opts,
        DockView,
    )
    .expect("open frosted docked editor");
    assert_eq!(ed.backdrop(), Backdrop::Frosted);
    assert_eq!(ed.window().granted_backdrop(), Backdrop::Frosted);

    // Compositor-driven resize (e.g. Wayland zwlr_layer_surface_configure) must sync NativeWindow::size
    ed.window_mut()
        .push_event(moose_morf::NativeEvent::Resize(480, 1620));
    let _ = ed.tick(1.0 / 60.0).expect("tick after resize");
    assert_eq!(ed.window().size(), (480, 1620));
    assert_eq!(ed.logical_size(), (320, 1080));

    // Live backdrop toggle: Frosted -> Translucent -> Opaque
    assert_eq!(
        ed.set_backdrop(Backdrop::Translucent),
        Backdrop::Translucent
    );
    assert_eq!(ed.backdrop(), Backdrop::Translucent);
    assert_eq!(ed.set_backdrop(Backdrop::Opaque), Backdrop::Opaque);
    assert_eq!(ed.backdrop(), Backdrop::Opaque);
    ed.close();
}

#[test]
fn plugin_editor_with_backdrop_propagates_clamps_and_updates_live() {
    // 1. Docked headless with Frosted backdrop + live toggle to Opaque
    let mut ed = PluginEditor::new("MORF", (640, 480), (200, 200), |_| DockView)
        .with_backdrop(Backdrop::Frosted);
    let closed = Arc::new(AtomicBool::new(false));
    let cb = Arc::clone(&closed);
    assert!(ed.open_docked_headless(
        test_ctx(),
        "MORF — Side Panel (Left)",
        DockOptions::new(DockEdge::Left, 220, None),
        Some((0, 0, 1920, 1080)),
        Arc::new(move || cb.store(true, Ordering::Release)),
    ));
    assert_eq!(ed.granted_backdrop(), Backdrop::Frosted);
    ed.set_backdrop(Backdrop::Opaque);
    assert!(
        wait_until(Duration::from_secs(2), || ed.granted_backdrop()
            == Backdrop::Opaque),
        "expected live set_backdrop(Opaque), got {:?}",
        ed.granted_backdrop(),
    );
    ed.close();
    assert_eq!(ed.granted_backdrop(), Backdrop::Opaque);

    // 2. Detached headless clamps Frosted down to Translucent when platform caps only support Translucent
    let mut ed2 = PluginEditor::new("MORF", (640, 480), (200, 200), |_| DockView)
        .with_backdrop(Backdrop::Frosted);
    ed2.open_headless_with(
        test_ctx(),
        None,
        Some(moose_morf::WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Translucent,
        }),
    );
    assert_eq!(ed2.granted_backdrop(), Backdrop::Translucent);
    ed2.close();
}
