#![forbid(unsafe_code)]
//! Integration tests for MORF 2 host sizing (Ask 1), native drop/drag/screenshot fixes (#466),
//! and plugin floating windows (Decision 1).

use morf::raw::Focus as _;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use moose_core::editor::{Editor, RawWindowHandle, for_test_params};
use moose_morf::plugin::{PluginEditor, PluginWindowManager};
use moose_morf::{MorfEditor, NativeButton, NativeCursor, NativeEvent, NativeMods, ParentWindow};
use moose_params::DynamicParams;
use morf::prelude::{Cursor, col, row, spacer, text};
use morf::{Ui, host::View};
use morf_os::dnd::{DropData, InboundDropEvent};
use morf_os::{
    Backdrop, MAX_PLUGIN_WINDOWS, Placement, PluginWindowEvent, UserIntent, WindowCaps,
    WindowRefused, WindowRequest,
};

fn empty_params() -> Arc<dyn moose_params::Params> {
    Arc::new(DynamicParams::<0>::new())
}

fn test_ctx() -> moose_core::editor::PluginContext {
    for_test_params(empty_params())
}

#[derive(Default)]
struct ZoomButtonView {
    clicks: usize,
}
impl View for ZoomButtonView {
    fn user_scale_override(&self) -> Option<f32> {
        Some(2.0)
    }
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        if ui.clicked("target") {
            self.clicks += 1;
        }
        let b = row([text("HIT")]).focusable().id("target");
        col([
            spacer().h(60.0),
            row([spacer().w(250.0), b.w(100.0).h(80.0)]),
        ])
    }
}

#[derive(Default)]
struct DropAndDragView {
    dropped: Vec<PathBuf>,
    drag_path: Option<PathBuf>,
    started_drag: bool,
    hover_seen: bool,
}
impl View for DropAndDragView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        if let Some(files) = ui.files() {
            if files.dropped {
                self.dropped = files.paths.clone();
            } else if !files.paths.is_empty() {
                self.hover_seen = true;
            }
        }
        if !self.started_drag
            && let Some(p) = self.drag_path.clone()
        {
            ui.drag_files(vec![p]);
            self.started_drag = true;
        }
        row([text("DROP")])
            .w(320.0)
            .h(160.0)
            .pad(8.0)
            .cursor(Cursor::Pointer)
    }
}

struct HugeMinView;
impl View for HugeMinView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        row([text("HUGE")]).min_w(2400.0).min_h(2200.0)
    }
}

struct SimpleView;
impl View for SimpleView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        let _ = ui.clicked("ok");
        row([
            text("SIMPLE"),
            row([text("OK")]).focusable().id("ok").w(120.0).h(40.0),
        ])
        .pad(12.0)
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let dl = Instant::now() + timeout;
    while Instant::now() < dl {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

/// Regression test for #466 bug 1: clicking after a host resize on a zoom-to-fit view must hit
/// the control at its resized visual coordinates (no double zoom division).
#[test]
fn pointer_targeting_after_resize_with_zoom_view() {
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        400,
        200,
        1.0,
        "Zoom",
        ZoomButtonView::default(),
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    // Host resizes window to 800x400 logical (view zoom = 800 / 400 = 2.0) at 1.5x DPI.
    let (zoom, dpi) = (2.0_f32, 1.5_f32);
    ed.resize(800, 400, f64::from(dpi));
    assert!(ed.tick(1.0 / 60.0).expect("resize tick"));
    // Oracle: a layout-space point lands at physical = layout * zoom * dpi.
    let r = ed.driver().ui().rect("target").expect("button laid out");
    let (px, py) = (
        (r.x + r.w / 2.0) * zoom * dpi,
        (r.y + r.h / 2.0) * zoom * dpi,
    );
    let mods = NativeMods::default();
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(px, py, mods));
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        px,
        py,
        mods,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("down tick"));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, mods));
    assert!(ed.tick(1.0 / 60.0).expect("up tick"));
    assert_eq!(
        ed.driver().view().clicks,
        1,
        "click at the zoomed button centre ({px}, {py}) must register"
    );
    ed.close();
}

/// Regression test for #466 bug 2: MorfEditor::tick must automatically deliver inbound OS file drops,
/// sync OS cursor shape, and dispatch outbound file drags without manual os_bridge calls.
#[test]
fn morf_editor_tick_delivers_file_drops_cursor_and_outbound_drag_automatically() {
    let wav = std::env::temp_dir().join("morf_next_auto_drag.wav");
    std::fs::write(&wav, b"RIFF0000WAVE").expect("write temp wav");
    let view = DropAndDragView {
        drag_path: Some(wav.clone()),
        ..DropAndDragView::default()
    };
    let mut ed =
        MorfEditor::open(ParentWindow::Headless, 320, 160, 2.0, "DnD", view).expect("open");
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(80.0, 80.0, NativeMods::default()));
    assert!(ed.tick(1.0 / 60.0).expect("init tick"));
    assert_eq!(
        ed.window().cursor(),
        NativeCursor::Pointer,
        "MorfEditor::tick must sync OS cursor"
    );
    let drags = ed.window_mut().take_outbound_drags();
    assert_eq!(
        drags.len(),
        1,
        "MorfEditor::tick must dispatch ui.drag_files to NativeWindow::start_file_drag"
    );
    assert_eq!(drags[0].0, vec![wav.clone()]);

    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
            wav.to_string_lossy().into_owned(),
        ])));
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 160.0, y: 80.0 });
    assert!(ed.tick(1.0 / 60.0).expect("hover tick"));
    assert!(
        ed.driver().view().hover_seen,
        "hover file drop must reach view"
    );

    ed.window_mut()
        .push_file_drop(InboundDropEvent::Drop(DropData::Files(vec![
            wav.to_string_lossy().into_owned(),
        ])));
    assert!(ed.tick(1.0 / 60.0).expect("drop tick"));
    assert_eq!(
        ed.driver().view().dropped,
        vec![wav.clone()],
        "dropped WAV path must reach view via MorfEditor::tick"
    );
    let _ = std::fs::remove_file(&wav);
    ed.close();
}

/// Regression test for #466 bug 3: PluginEditor must implement Editor::screenshot and render pixels.
#[test]
fn plugin_editor_screenshot_renders_non_empty_pixels() {
    let mut ed = PluginEditor::new("SHOT", (320, 160), (200, 100), |_| SimpleView);
    ed.set_scale_factor(2.0);
    let shot = ed.screenshot(empty_params());
    let (pixels, w, h) = shot.expect("PluginEditor::screenshot must render pixels");
    assert_eq!((w, h), (640, 320));
    assert_eq!(pixels.len(), (w * h * 4) as usize);
    let (quads, _) = pixels.as_chunks::<4>();
    let varied = quads.iter().filter(|px| **px != quads[0]).count();
    assert!(
        varied > 200,
        "screenshot must contain rendered view content, got {varied} differing pixels"
    );
}

/// Ask 1: set_size, set_scale_factor, window_scale, and persist-once-on-close on PluginEditor.
#[test]
fn plugin_editor_forwards_size_and_scale_and_persists_once_on_close() {
    let saved: Arc<Mutex<Vec<(u32, u32)>>> = Arc::new(Mutex::new(Vec::new()));
    let saved_cb = Arc::clone(&saved);
    let mut ed = PluginEditor::new("HOST", (400, 240), (200, 120), |_| SimpleView)
        .on_close_size(move |sz| saved_cb.lock().expect("lock").push(sz));

    assert_eq!(
        ed.window_scale(),
        None,
        "closed editor must report window_scale() == None"
    );
    ed.open_headless(test_ctx());
    assert!(ed.is_open());
    if !cfg!(target_os = "macos") {
        assert_eq!(
            ed.window_scale(),
            Some(1.0),
            "open editor must immediately report live scale"
        );
    } else {
        assert_eq!(ed.window_scale(), None);
    }

    assert!(ed.set_size(640, 360));
    ed.set_scale_factor(1.5);
    assert!(
        wait_until(Duration::from_secs(2), || ed.size() == (640, 360)
            && (cfg!(target_os = "macos") || ed.window_scale() == Some(1.5))),
        "open editor thread must apply forwarded set_size and set_scale_factor"
    );

    assert!(
        saved.lock().expect("lock").is_empty(),
        "size must NOT be persisted while editor is open"
    );
    ed.close();
    assert_eq!(
        ed.window_scale(),
        None,
        "closed editor must return window_scale() == None"
    );
    assert_eq!(
        *saved.lock().expect("lock"),
        vec![(640, 360)],
        "size must be persisted exactly once on close"
    );
    ed.close();
    assert_eq!(
        saved.lock().expect("lock").len(),
        1,
        "idempotent second close must not persist again"
    );
}

/// Ask 1: grow-to-minimum must be bounded by declared minimum and monitor work area.
#[test]
fn grow_to_minimum_is_bounded_by_declared_min_and_work_area() {
    let mut ed = MorfEditor::open(ParentWindow::Headless, 400, 300, 1.0, "Clamp", HugeMinView)
        .expect("open");
    ed.set_declared_min_size((500, 350));
    ed.window_mut().set_work_area(Some((0, 0, 1280, 720)));
    assert!(ed.tick(1.0 / 60.0).expect("tick"));
    assert_eq!(
        ed.logical_size(),
        (1280, 720),
        "grow-to-minimum must clamp to monitor work area"
    );

    // Declared min wins when monitor work area is smaller than declared min.
    let mut ed2 =
        MorfEditor::open(ParentWindow::Headless, 300, 200, 1.0, "Tiny", SimpleView).expect("open");
    ed2.set_declared_min_size((640, 480));
    ed2.window_mut().set_work_area(Some((0, 0, 500, 400)));
    assert!(ed2.tick(1.0 / 60.0).expect("tick"));
    assert_eq!(
        ed2.logical_size(),
        (640, 480),
        "declared minimum must win over smaller work area"
    );
}

/// Ask 1: Wayland embedding flag and safe failure handling for bad nested sockets/tokens.
#[test]
fn wayland_embedding_contract_and_bad_nested_handles() {
    let mut ed = PluginEditor::new("WL", (320, 200), (200, 120), |_| SimpleView);
    assert_eq!(ed.supports_wayland_embedding(), cfg!(target_os = "linux"));
    ed.open(
        RawWindowHandle::WaylandNested {
            socket: -1,
            token: std::ptr::null(),
        },
        test_ctx(),
    );
    assert!(
        !ed.is_open(),
        "invalid WaylandNested handle must fail cleanly without panicking"
    );
}

/// Decision 1: plugin floating windows manager (open, grant, close, user close, limit, unsupported, host visibility).
#[test]
fn plugin_window_manager_lifecycle_caps_limit_and_visibility() {
    let mut owner =
        morf_os::NativeWindow::open(ParentWindow::Headless, 640, 400, "Main").expect("open");
    owner.set_work_area(Some((0, 0, 1920, 1080)));
    let caps = WindowCaps {
        windows: true,
        transient: true,
        positioning: true,
        backdrop: Backdrop::Translucent,
    };
    owner.set_window_caps(caps);

    let mut mgr = PluginWindowManager::new(owner.window_caps());
    let req = WindowRequest {
        title: "Settings".into(),
        size: (360, 240),
        min_size: (200, 120),
        resizable: true,
        backdrop: Backdrop::Frosted,
        placement: Placement::Centered,
        focus: true,
    };
    let opened = mgr
        .open_with_view(
            &owner,
            req.clone(),
            UserIntent::from_input(7, 42),
            SimpleView,
        )
        .expect("open");
    assert_eq!(
        opened.backdrop,
        Backdrop::Translucent,
        "granted backdrop must clamp Frosted down to caps.backdrop (Translucent)"
    );
    assert!(mgr.is_open(opened.id));
    assert_eq!(mgr.count(), 1);
    assert_eq!(
        mgr.window(opened.id).and_then(|w| w.headless_visible()),
        Some(true)
    );

    mgr.set_host_visibility(false);
    assert_eq!(mgr.count(), 1, "hiding host must keep plugin window count");
    assert_eq!(
        mgr.window(opened.id).and_then(|w| w.headless_visible()),
        Some(false)
    );
    mgr.set_host_visibility(true);
    assert_eq!(
        mgr.window(opened.id).and_then(|w| w.headless_visible()),
        Some(true)
    );

    mgr.set_title(opened.id, "Preferences");
    assert_eq!(
        mgr.window(opened.id).and_then(|w| w.headless_title()),
        Some("Preferences")
    );

    // User closes window via WM close event.
    mgr.window_mut(opened.id)
        .expect("win")
        .push_event(NativeEvent::CloseRequested);
    let _ = mgr.tick_all(1.0 / 60.0);
    assert!(!mgr.is_open(opened.id));
    assert_eq!(mgr.count(), 0);
    assert_eq!(
        mgr.drain_events(),
        vec![PluginWindowEvent::Closed(opened.id)]
    );

    // Enforces MAX_PLUGIN_WINDOWS limit.
    for i in 0..MAX_PLUGIN_WINDOWS {
        assert!(
            mgr.open_with_view(
                &owner,
                req.clone(),
                UserIntent::from_input(i as u32 + 1, 100),
                SimpleView
            )
            .is_ok()
        );
    }
    assert_eq!(
        mgr.open_with_view(
            &owner,
            req.clone(),
            UserIntent::from_input(99, 200),
            SimpleView
        ),
        Err(WindowRefused::Limit)
    );
    mgr.close_all();
    assert_eq!(mgr.count(), 0);

    // Refuses when caps.windows == false.
    let mut denied = PluginWindowManager::new(WindowCaps::default());
    assert_eq!(
        denied.open_with_view(&owner, req, UserIntent::from_input(1, 1), SimpleView),
        Err(WindowRefused::Unsupported)
    );
}

/// Decision 1: PluginEditor::close guarantees plugin_window_count() == 0 and host_visibility preserves count.
#[test]
fn plugin_editor_closes_all_plugin_windows_on_close() {
    let opened_count = Arc::new(AtomicUsize::new(0));
    let oc = Arc::clone(&opened_count);
    struct SpawnerView {
        wins: moose_morf::plugin::EditorWindows,
        spawned: bool,
        opened_count: Arc<AtomicUsize>,
    }
    impl View for SpawnerView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            if !self.spawned {
                self.spawned = true;
                let req = WindowRequest {
                    title: "Pane".into(),
                    size: (240, 160),
                    min_size: (120, 80),
                    resizable: true,
                    backdrop: Backdrop::Frosted,
                    placement: Placement::Centered,
                    focus: true,
                };
                let _ = self
                    .wins
                    .queue_open(req, UserIntent::from_input(1, 1), SimpleView);
                self.opened_count.fetch_add(1, Ordering::AcqRel);
            }
            row([text("MAIN")]).pad(8.0)
        }
    }
    let mut ed = PluginEditor::new_with_windows("FLOAT", (400, 240), (200, 120), move |_, wins| {
        SpawnerView {
            wins,
            spawned: false,
            opened_count: Arc::clone(&oc),
        }
    });
    ed.open_headless(test_ctx());
    assert!(
        wait_until(Duration::from_secs(2), || ed.plugin_window_count() == 1),
        "plugin window must open on editor thread"
    );
    ed.host_visibility(false);
    ed.host_visibility(true);
    assert_eq!(
        ed.plugin_window_count(),
        1,
        "host_visibility toggle must keep open plugin window count"
    );
    ed.close();
    assert_eq!(
        ed.plugin_window_count(),
        0,
        "plugin_window_count() must be 0 after Editor::close returns"
    );
}
