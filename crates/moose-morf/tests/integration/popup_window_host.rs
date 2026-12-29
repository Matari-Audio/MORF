#![forbid(unsafe_code)]
//! Integration tests for [`PopupWindowHost`], [`PopupWindowSpec`], and [`supports_native_popups`].

use std::cell::Cell;
use std::rc::Rc;

use moose_morf::{
    Backdrop, EditorWindows, NativeEvent, NativeWindow, ParentWindow, Placement,
    PluginWindowManager, PopupWindowHost, PopupWindowSpec, UserIntent, WindowCaps, WindowId,
    WindowRequest, supports_native_popups,
};
use morf::host::View;
use morf::prelude::{El, Ui, row, text};
use morf_os::MAX_PLUGIN_WINDOWS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogKey {
    Settings,
    About,
    Diagnostics,
}

struct StubDialogView {
    label: &'static str,
    builds: Rc<Cell<usize>>,
}

impl View for StubDialogView {
    fn build(&mut self, _ui: &mut Ui) -> El {
        self.builds.set(self.builds.get() + 1);
        row([text(self.label)]).pad(8.0)
    }
}

fn headless_owner(caps: WindowCaps) -> (NativeWindow, PluginWindowManager, EditorWindows) {
    let mut owner =
        NativeWindow::open(ParentWindow::Headless, 640, 400, "Main").expect("open headless owner");
    owner.set_work_area(Some((0, 0, 1920, 1080)));
    owner.set_window_caps(caps);
    let mgr = PluginWindowManager::new(owner.window_caps());
    let wins = EditorWindows::headless(owner.window_caps());
    (owner, mgr, wins)
}

fn full_caps() -> WindowCaps {
    WindowCaps {
        windows: true,
        transient: true,
        positioning: true,
        backdrop: Backdrop::Frosted,
    }
}

fn first_open_id(mgr: &PluginWindowManager) -> Option<WindowId> {
    (1..=64u32)
        .filter_map(WindowId::new)
        .find(|&id| mgr.is_open(id))
}

#[test]
fn supports_native_popups_respects_window_caps() {
    let unsupported = EditorWindows::headless(WindowCaps::default());
    assert!(
        !supports_native_popups(&unsupported),
        "caps.windows == false must disable native popups"
    );

    let supported = EditorWindows::headless(full_caps());
    assert!(
        supports_native_popups(&supported),
        "caps.windows == true on non-Wine host must enable native popups"
    );
}

#[test]
fn spec_clamps_size_between_min_and_max() {
    let spec = PopupWindowSpec::new("Settings", (900, 120))
        .min_size((300, 200))
        .max_size((600, 500))
        .backdrop(Backdrop::Frosted)
        .placement(Placement::NearEditor { dx: 16, dy: 24 })
        .resizable(false)
        .focus(false);
    let req = spec.to_window_request();
    assert_eq!(req.title, "Settings");
    assert_eq!(req.size, (600, 200));
    assert_eq!(req.min_size, (300, 200));
    assert_eq!(req.backdrop, Backdrop::Frosted);
    assert_eq!(req.placement, Placement::NearEditor { dx: 16, dy: 24 });
    assert!(!req.resizable);
    assert!(!req.focus);
}

#[test]
fn open_reconcile_idempotent_updates_and_close_when_removed() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let spawn_count = Rc::new(Cell::new(0usize));
    let builds = Rc::new(Cell::new(0usize));

    let spec = PopupWindowSpec::new("Settings", (440, 320))
        .min_size((320, 240))
        .backdrop(Backdrop::Opaque);

    // Frame 1: request Settings popup -> queues WindowRequest.
    let active = host.sync(&wins, &[(DialogKey::Settings, spec.clone())], |_| {
        spawn_count.set(spawn_count.get() + 1);
        Box::new(StubDialogView {
            label: "Settings",
            builds: Rc::clone(&builds),
        })
    });
    assert!(active);
    assert_eq!(spawn_count.get(), 1);
    assert_eq!(host.open_count(), 1);
    assert!(host.is_key_open(DialogKey::Settings));

    // Host flushes ops -> native child window actually opens.
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 1);
    let id = first_open_id(&mgr).expect("window id must be open");
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_title),
        Some("Settings")
    );

    // Frame 2: same desired set -> resolves OpenedWindow and does NOT reopen.
    let updated_spec = spec
        .clone()
        .title("Preferences")
        .backdrop(Backdrop::Frosted);

    assert!(
        host.sync(&wins, &[(DialogKey::Settings, updated_spec)], |_| {
            spawn_count.set(spawn_count.get() + 1);
            Box::new(StubDialogView {
                label: "Duplicate",
                builds: Rc::clone(&builds),
            })
        })
    );
    assert_eq!(
        spawn_count.get(),
        1,
        "already-open key must not be re-opened on subsequent frames"
    );
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 1);
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_title),
        Some("Preferences"),
        "live title update must propagate to open window"
    );
    assert_eq!(
        mgr.backdrop(id),
        Some(Backdrop::Frosted),
        "live backdrop update must propagate to open window"
    );
    assert_eq!(
        host.granted_backdrop(DialogKey::Settings),
        Some(Backdrop::Frosted)
    );

    // Frame 3: remove Settings from desired -> closes native window cleanly without reporting
    // a user close in `take_closed()`.
    assert!(host.sync(&wins, &[], |_| panic!("must not build view when closing")));
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 0);
    assert_eq!(host.open_count(), 0);
    assert!(
        host.take_closed().is_empty(),
        "host-initiated removal from desired must not report a user close"
    );
}

#[test]
fn closing_while_opening_tracks_orphan_and_closes_once_reply_arrives() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));
    let spec = PopupWindowSpec::new("Diagnostics", (480, 340));

    // Frame 1: queue open, do NOT flush yet (window is still in `Opening` state).
    assert!(host.sync(&wins, &[(DialogKey::Diagnostics, spec)], |_| {
        Box::new(StubDialogView {
            label: "Diagnostics",
            builds: Rc::clone(&builds),
        })
    }));
    assert_eq!(mgr.count(), 0);
    assert_eq!(host.open_count(), 1);

    // Frame 2: dismiss Diagnostics BEFORE the open reply arrives -> tracked as orphan.
    assert!(host.sync(&wins, &[], |_| panic!("no view expected")));
    assert_eq!(host.open_count(), 0);

    // Host flushes queued Open -> window opens briefly and fills the orphaned OpenReply.
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(
        mgr.count(),
        1,
        "queued open runs before orphan close can be scheduled"
    );

    // Frame 3: next sync (or poll) sees resolved orphan reply and queues immediate close.
    assert!(host.sync(&wins, &[], |_| panic!("no view expected")));
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(
        mgr.count(),
        0,
        "orphaned window must be immediately closed with zero leaked ghost windows"
    );
    assert!(
        host.take_closed().is_empty(),
        "dismissed orphan must not be reported as a user close"
    );
}

#[test]
fn window_refused_falls_back_closes_siblings_and_returns_false() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));

    let settings_spec = PopupWindowSpec::new("Settings", (400, 300));
    let about_spec = PopupWindowSpec::new("About", (320, 220));

    // Open first sibling window (Settings).
    assert!(host.sync(
        &wins,
        &[(DialogKey::Settings, settings_spec.clone())],
        |_| {
            Box::new(StubDialogView {
                label: "Settings",
                builds: Rc::clone(&builds),
            })
        }
    ));
    assert!(wins.flush_into(&mut mgr, &owner));
    let settings_id = first_open_id(&mgr).expect("settings window open");
    assert!(host.sync(
        &wins,
        &[(DialogKey::Settings, settings_spec.clone())],
        |_| { panic!("settings already open") }
    ));
    assert!(host.is_native_active());

    // Saturate the remaining plugin window slots on `mgr` so the next open hits `WindowRefused::Limit`.
    let filler_req = WindowRequest {
        title: "Filler".into(),
        size: (160, 120),
        min_size: (100, 80),
        resizable: false,
        backdrop: Backdrop::Opaque,
        placement: Placement::Centered,
        focus: false,
    };
    while mgr.count() < MAX_PLUGIN_WINDOWS {
        mgr.open_with_view(
            &owner,
            filler_req.clone(),
            UserIntent::from_input(0, 0),
            StubDialogView {
                label: "Filler",
                builds: Rc::clone(&builds),
            },
        )
        .expect("fill remaining manager slot");
    }

    // Request second sibling (About) -> queued open will be refused with `WindowRefused::Limit`.
    assert!(host.sync(
        &wins,
        &[
            (DialogKey::Settings, settings_spec.clone()),
            (DialogKey::About, about_spec.clone()),
        ],
        |_| Box::new(StubDialogView {
            label: "About",
            builds: Rc::clone(&builds),
        }),
    ));
    assert!(wins.flush_into(&mut mgr, &owner));

    // Next sync processes the refusal: flips `is_native_active()` to false, closes sibling Settings,
    // and returns `false` so the caller renders embedded modals.
    let active = host.sync(
        &wins,
        &[
            (DialogKey::Settings, settings_spec.clone()),
            (DialogKey::About, about_spec.clone()),
        ],
        |_| panic!("must not open views after refusal"),
    );
    assert!(!active, "sync must return false after WindowRefused");
    assert!(
        !host.is_native_active(),
        "is_native_active must flip to false after WindowRefused"
    );
    assert_eq!(host.open_count(), 0);

    // Flushing closes the sibling Settings window while leaving unrelated filler windows intact.
    assert!(wins.flush_into(&mut mgr, &owner));
    assert!(
        !mgr.is_open(settings_id),
        "sibling open window must be closed on fallback"
    );
    assert!(
        host.take_closed().is_empty(),
        "fallback must not report panels as user-closed so they stay open in embedded mode"
    );

    // Subsequent syncs stay in embedded fallback mode even if set_enabled(true) is called.
    host.set_enabled(true);
    assert!(!host.is_native_active());
    assert!(
        !host.sync(&wins, &[(DialogKey::Settings, settings_spec)], |_| {
            panic!("refused host must not attempt to reopen native windows")
        })
    );
}

#[test]
fn os_close_requested_pushes_key_into_take_closed_without_reopening() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));
    let spawn_count = Rc::new(Cell::new(0usize));
    let spec = PopupWindowSpec::new("About", (320, 220));

    // Open About window and settle to Open state.
    assert!(host.sync(&wins, &[(DialogKey::About, spec.clone())], |_| {
        spawn_count.set(spawn_count.get() + 1);
        Box::new(StubDialogView {
            label: "About",
            builds: Rc::clone(&builds),
        })
    }));
    assert!(wins.flush_into(&mut mgr, &owner));
    let id = first_open_id(&mgr).expect("about open");
    assert!(host.sync(&wins, &[(DialogKey::About, spec.clone())], |_| {
        panic!("about already open")
    }));

    // Simulate OS window manager close request (titlebar X / Alt+F4 / Cmd+W).
    mgr.window_mut(id)
        .expect("open child window")
        .push_event(NativeEvent::CloseRequested);
    let _ = mgr.tick_all(1.0 / 60.0);
    assert!(!mgr.is_open(id));
    assert!(wins.sync_from(&mut mgr));

    // Even if the caller has not yet cleared `desired` before calling `sync`, the host must record
    // the close for `take_closed()` and NOT immediately reopen the window.
    assert!(host.sync(&wins, &[(DialogKey::About, spec.clone())], |_| {
        spawn_count.set(spawn_count.get() + 1);
        Box::new(StubDialogView {
            label: "Reopened?",
            builds: Rc::clone(&builds),
        })
    }));
    assert_eq!(
        spawn_count.get(),
        1,
        "user-closed popup must not immediately reopen before caller calls take_closed()"
    );
    assert_eq!(host.take_closed(), vec![DialogKey::About]);
    assert!(
        host.take_closed().is_empty(),
        "second take_closed() must be empty"
    );

    // Once the caller acknowledges the close, reopening the same key later works normally.
    assert!(host.sync(&wins, &[(DialogKey::About, spec)], |_| {
        spawn_count.set(spawn_count.get() + 1);
        Box::new(StubDialogView {
            label: "AboutAgain",
            builds: Rc::clone(&builds),
        })
    }));
    assert_eq!(spawn_count.get(), 2);
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 1);
}

#[test]
fn raise_focuses_open_window_without_reopening() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));
    let spawn_count = Rc::new(Cell::new(0usize));

    // Open unfocused so we can observe `focus()` flipping `headless_focused()` to `true`.
    let spec = PopupWindowSpec::new("Settings", (400, 300)).focus(false);
    assert!(
        host.sync(&wins, &[(DialogKey::Settings, spec.clone())], |_| {
            spawn_count.set(spawn_count.get() + 1);
            Box::new(StubDialogView {
                label: "Settings",
                builds: Rc::clone(&builds),
            })
        })
    );
    assert!(wins.flush_into(&mut mgr, &owner));
    let id = first_open_id(&mgr).expect("settings open");
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_focused),
        Some(false),
        "window opened with focus=false must start unfocused"
    );

    // Reconcile to Open state, then request `raise(Settings)`.
    assert!(
        host.sync(&wins, &[(DialogKey::Settings, spec.clone())], |_| {
            panic!("must not reopen")
        })
    );
    host.raise(DialogKey::Settings);
    assert!(host.sync(&wins, &[(DialogKey::Settings, spec)], |_| {
        panic!("raise must not reopen")
    }));
    assert!(wins.flush_into(&mut mgr, &owner));

    assert_eq!(spawn_count.get(), 1);
    assert_eq!(mgr.count(), 1);
    assert!(mgr.is_open(id), "same WindowId must remain open");
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_focused),
        Some(true),
        "raise(key) must focus the existing open window"
    );
}

#[test]
fn unsupported_caps_and_set_enabled_false_fall_back_cleanly() {
    // 1. Unsupported caps: sync immediately returns false and spawns nothing.
    let (_owner_u, mgr_u, wins_u) = headless_owner(WindowCaps::default());
    let mut host_u: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    assert!(!host_u.sync(
        &wins_u,
        &[(
            DialogKey::Settings,
            PopupWindowSpec::new("Settings", (360, 260))
        )],
        |_| panic!("must not build view when caps.windows is false"),
    ));
    assert_eq!(mgr_u.count(), 0);

    // 2. Runtime `set_enabled(false)` closes any open native window and falls back.
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));
    let spec = PopupWindowSpec::new("Settings", (360, 260));
    assert!(
        host.sync(&wins, &[(DialogKey::Settings, spec.clone())], |_| {
            Box::new(StubDialogView {
                label: "Settings",
                builds: Rc::clone(&builds),
            })
        })
    );
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 1);

    host.set_enabled(false);
    assert!(!host.is_native_active());
    assert!(!host.sync(&wins, &[(DialogKey::Settings, spec)], |_| {
        panic!("must not build view when disabled")
    }));
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 0);
}

#[test]
fn raise_while_opening_defers_focus_until_window_resolves() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));
    let spec = PopupWindowSpec::new("Diagnostics", (400, 280)).focus(false);

    // Queue open and request raise before the host flushes the open op.
    host.raise(DialogKey::Diagnostics);
    assert!(
        host.sync(&wins, &[(DialogKey::Diagnostics, spec.clone())], |_| {
            Box::new(StubDialogView {
                label: "Diagnostics",
                builds: Rc::clone(&builds),
            })
        })
    );
    assert!(wins.flush_into(&mut mgr, &owner));
    let id = first_open_id(&mgr).expect("diagnostics open");
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_focused),
        Some(false)
    );

    // Next poll resolves the Opening entry and queues the deferred focus.
    assert!(host.poll(&wins));
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(
        mgr.window(id).and_then(NativeWindow::headless_focused),
        Some(true),
        "deferred raise must focus window as soon as Opening resolves"
    );
}

#[test]
fn popup_window_host_live_resizes_when_spec_changes_without_overriding_manual_resize() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds = Rc::new(Cell::new(0usize));

    let spec_100 = PopupWindowSpec::new("Settings", (440, 420)).min_size((320, 220));
    assert!(host.sync(&wins, &[(DialogKey::Settings, spec_100)], |_| {
        Box::new(StubDialogView {
            label: "Settings",
            builds: Rc::clone(&builds),
        })
    }));
    assert!(wins.flush_into(&mut mgr, &owner));
    let id = first_open_id(&mgr).expect("settings popup open");
    assert_eq!(mgr.logical_size(id), Some((440, 420)));
    assert_eq!(mgr.declared_min_size(id), Some((320, 220)));

    // Promote entry to Open and live-resize to 150% scaled bounds while already open.
    let spec_150 = PopupWindowSpec::new("Settings", (660, 630)).min_size((480, 330));
    assert!(
        host.sync(&wins, &[(DialogKey::Settings, spec_150.clone())], |_| {
            panic!("must reuse open popup instead of rebuilding view on live resize")
        })
    );
    assert!(wins.flush_into(&mut mgr, &owner));
    assert_eq!(mgr.count(), 1);
    assert_eq!(mgr.logical_size(id), Some((660, 630)));
    assert_eq!(mgr.declared_min_size(id), Some((480, 330)));

    // Simulate user manually resizing the popup; syncing the same unchanged spec must not clobber it.
    mgr.resize_window(id, (720, 680), (480, 330));
    assert_eq!(mgr.logical_size(id), Some((720, 680)));
    assert!(host.sync(&wins, &[(DialogKey::Settings, spec_150)], |_| {
        panic!("must keep open popup")
    }));
    let _ = wins.flush_into(&mut mgr, &owner);
    assert_eq!(
        mgr.logical_size(id),
        Some((720, 680)),
        "syncing an unchanged PopupWindowSpec must not override manual user resize"
    );
}

#[test]
fn popup_window_host_propagates_and_rebinds_diag_session() {
    use moose_core::diagnostics::{
        SessionGuard, SessionInfo, current_session, with_active_session,
    };
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-popup-host-diag-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "1.0.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };

    let id_a = "com.matari.test.popup_host_diag.a";
    let id_b = "com.matari.test.popup_host_diag.b";
    let id_c = "com.matari.test.popup_host_diag.c";

    let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
    let session_a = guard_a.handle();
    let guard_c = SessionGuard::begin_in(&dir, sample_info(id_c));
    let session_c = guard_c.handle();
    let guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));
    let session_b = guard_b.handle();

    let (owner, mut mgr, wins) = headless_owner(full_caps());
    wins.bind_diagnostics_session(session_a);
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let observed = Rc::new(RefCell::new(Vec::new()));
    let dirty = Rc::new(Cell::new(true));

    struct DiagPopupView {
        observed: Rc<RefCell<Vec<Option<String>>>>,
        dirty: Rc<Cell<bool>>,
    }
    impl View for DiagPopupView {
        fn changed(&mut self) -> bool {
            self.dirty.replace(false)
        }
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.observed
                .borrow_mut()
                .push(current_session().map(|s| s.plugin_identity().0));
            row([text("Diag")]).pad(8.0)
        }
    }

    let spec = PopupWindowSpec::new("Diagnostics", (400, 260));
    assert!(host.sync(&wins, &[(DialogKey::Diagnostics, spec)], |_| {
        Box::new(DiagPopupView {
            observed: Rc::clone(&observed),
            dirty: Rc::clone(&dirty),
        })
    }));
    assert!(wins.flush_into(&mut mgr, &owner));

    // Tick child popup directly while outer TLS holds session B.
    with_active_session(&session_b, || {
        assert!(mgr.tick_all(1.0 / 60.0));
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );
    });
    assert_eq!(
        observed.borrow().last().and_then(Option::as_deref),
        Some(id_a),
        "popup opened via EditorWindows must observe session A"
    );

    // Rebind EditorWindows AFTER the popup is already open and tick mgr directly (no re-flush).
    wins.bind_diagnostics_session(session_c);
    dirty.set(true);
    with_active_session(&session_b, || {
        assert!(mgr.tick_all(1.0 / 60.0));
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );
    });
    assert_eq!(
        observed.borrow().last().and_then(Option::as_deref),
        Some(id_c),
        "rebound EditorWindows session must update already-open popups immediately"
    );
}

#[test]
fn l4a14_unchanged_sync_does_not_rebuild_untouched_sibling_popups() {
    let (owner, mut mgr, wins) = headless_owner(full_caps());
    let mut host: PopupWindowHost<DialogKey> = PopupWindowHost::new(true);
    let builds_settings = Rc::new(Cell::new(0usize));
    let builds_about = Rc::new(Cell::new(0usize));

    // Explicit 8-field struct literal proves 2.x source compatibility for external callers.
    let spec_settings = PopupWindowSpec {
        title: String::from("Settings"),
        size: (400, 300),
        min_size: (400, 300),
        max_size: None,
        resizable: true,
        placement: Placement::Centered,
        backdrop: Backdrop::Opaque,
        focus: true,
    };
    let spec_about = PopupWindowSpec::new("About", (320, 220));
    host.set_content_revision(DialogKey::Settings, 1);
    host.set_content_revision(DialogKey::About, 1);
    let desired = [
        (DialogKey::Settings, spec_settings.clone()),
        (DialogKey::About, spec_about.clone()),
    ];

    assert!(host.sync(&wins, &desired, |key| match key {
        DialogKey::Settings => Box::new(StubDialogView {
            label: "Settings",
            builds: Rc::clone(&builds_settings),
        }),
        DialogKey::About => Box::new(StubDialogView {
            label: "About",
            builds: Rc::clone(&builds_about),
        }),
        DialogKey::Diagnostics => unreachable!(),
    }));
    assert!(wins.flush_into(&mut mgr, &owner));
    // Drain warmup frames + promotion frame.
    for _ in 0..4 {
        let _ = host.poll(&wins);
        let _ = mgr.tick_all(1.0 / 60.0);
    }
    let settled_settings = builds_settings.get();
    let settled_about = builds_about.get();
    assert!(settled_settings >= 1 && settled_about >= 1);

    // Repeated unchanged syncs & unchanged content revisions must NOT trigger rebuilds.
    for _ in 0..5 {
        host.set_content_revision(DialogKey::Settings, 1);
        host.set_content_revision(DialogKey::About, 1);
        assert!(host.sync(&wins, &desired, |_| panic!("must not respawn")));
        assert!(
            !mgr.tick_all(1.0 / 60.0),
            "unchanged sync must leave static child popups idle"
        );
    }
    assert_eq!(builds_settings.get(), settled_settings);
    assert_eq!(builds_about.get(), settled_about);

    // Mutating only Settings' content_revision must rebuild ONLY Settings, leaving About idle.
    host.set_content_revision(DialogKey::Settings, 2);
    assert!(host.sync(&wins, &desired, |_| panic!("must not respawn")));
    assert!(mgr.tick_all(1.0 / 60.0));
    assert_eq!(builds_settings.get(), settled_settings + 1);
    assert_eq!(
        builds_about.get(),
        settled_about,
        "untouched sibling popup must not rebuild when only Settings changed"
    );
}
