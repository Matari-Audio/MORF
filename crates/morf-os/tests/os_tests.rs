#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
use morf_os::WindowError;
use morf_os::dnd::{
    DRAG_PREVIEW_SIZE, DragCoordinator, DragError, DragPreview, DropData, DropEffect,
    HeadlessDragPort, InboundDropEvent, OutboundDragSpec,
};
use morf_os::{
    DesktopProtocol, DragPayload, DragSession, FocusAction, FrameDecision, IdleScheduler, KeyCode,
    KeyDisposition, KeyEvent, KeyboardPolicy, LogicalPoint, LogicalRect, LogicalSize, Modifiers,
    NativeCommand, NativeEvent, NativeKey, NativeMods, NativeWindow, OsWindowDriver, ParentWindow,
    PluginFormat, PopoverPlacement, PopoverWindowKind, RawParentHandle, RawSurfaceHandle,
    ScaleFactor, WS_POPUP, WakeFlag, WakeHandle, WidgetId,
};

#[test]
fn daw_embed_escaping_popover_0hz_idle_keyboard_and_drag() {
    let mut drv = OsWindowDriver::new(DesktopProtocol::WindowsWin32DComp);
    let child = drv
        .create_child_view(
            RawParentHandle::Hwnd(0xDEAD_BEEF),
            PluginFormat::Vst3,
            LogicalRect::new(0.0, 0.0, 800.0, 500.0),
            ScaleFactor::new(1.5).expect("scale"),
        )
        .expect("child");
    let _pop = drv
        .spawn_escaping_popover(
            child,
            LogicalRect::new(720.0, 460.0, 60.0, 28.0),
            LogicalSize::new(200.0, 160.0),
            PopoverPlacement::Below,
            LogicalRect::new(0.0, 0.0, 1920.0, 1080.0),
        )
        .expect("pop");
    let cmds = drv.drain_commands();
    assert_eq!(cmds.len(), 2);
    assert!(matches!(
        cmds[1],
        NativeCommand::SpawnEscapingPopover {
            window_kind: PopoverWindowKind::Win32Popup {
                style: WS_POPUP,
                ..
            },
            ..
        }
    ));

    let wake = WakeFlag::new();
    let mut sched = IdleScheduler::new(wake.clone());
    assert_eq!(sched.poll_step(), FrameDecision::Sleep0Hz);
    wake.signal();
    assert!(matches!(sched.poll_step(), FrameDecision::Render { .. }));
    assert_eq!(sched.poll_step(), FrameDecision::Sleep0Hz);

    let mut kb = KeyboardPolicy::new(DesktopProtocol::WindowsWin32DComp);
    assert_eq!(
        kb.handle_key(KeyEvent {
            code: KeyCode::Space,
            modifiers: Modifiers::default()
        })
        .0,
        KeyDisposition::PassToDawHost
    );
    assert_eq!(kb.set_text_focused(true), FocusAction::GrabWin32Focus);
    assert_eq!(
        kb.handle_key(KeyEvent {
            code: KeyCode::Space,
            modifiers: Modifiers::default()
        })
        .0,
        KeyDisposition::ConsumedByPlugin
    );
    let (none, ctrl, meta, alt) = (
        Modifiers::default(),
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        Modifiers {
            meta: true,
            ..Default::default()
        },
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    for (code, mods, want) in [
        (KeyCode::F(1), none, KeyDisposition::PassToDawHost),
        (KeyCode::Char('s'), ctrl, KeyDisposition::PassToDawHost),
        (KeyCode::Char('q'), meta, KeyDisposition::PassToDawHost),
        (KeyCode::Escape, ctrl, KeyDisposition::PassToDawHost),
        (KeyCode::Char('c'), ctrl, KeyDisposition::ConsumedByPlugin),
        (KeyCode::Backspace, ctrl, KeyDisposition::ConsumedByPlugin),
        (KeyCode::ArrowLeft, alt, KeyDisposition::ConsumedByPlugin),
        (KeyCode::Char('@'), alt, KeyDisposition::ConsumedByPlugin),
    ] {
        assert_eq!(
            kb.handle_key(KeyEvent {
                code,
                modifiers: mods
            })
            .0,
            want
        );
    }
    assert_eq!(
        kb.handle_key(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::default()
        })
        .1,
        FocusAction::ReleaseWin32FocusToHost
    );

    let mut drag = DragSession::begin(
        WidgetId(1),
        DragPayload::ModulationSource {
            source_id: 7,
            label: "LFO 1".into(),
        },
        LogicalRect::new(0.0, 0.0, 40.0, 20.0),
    );
    drag.update(LogicalPoint::new(100.0, 50.0), Some(WidgetId(99)));
    assert!(drag.drop_on(WidgetId(99)).is_some());
}

#[test]
fn coordinator_enforces_single_outbound_and_tracks_inbound_drops() {
    let (w, h) = DRAG_PREVIEW_SIZE;
    let preview = DragPreview::new(w, h, vec![255; (w * h * 4) as usize]).expect("preview");
    let spec = OutboundDragSpec {
        data: DropData::Files(vec!["/tmp/audio_clip.wav".into()]),
        preview: Some(preview),
        allowed: vec![DropEffect::Copy],
    };
    let mut coord = DragCoordinator::new();
    let mut port = HeadlessDragPort::new(DropEffect::Copy);

    assert_eq!(coord.start_drag(&mut port, &spec), Ok(DropEffect::Copy));
    assert_eq!(coord.start_drag(&mut port, &spec), Err(DragError::Busy));
    assert_eq!(coord.finish_drag(), Some(DropEffect::Copy));

    let inbound = DropData::Files(vec!["/samples/kick.wav".into()]);
    coord.handle_inbound(InboundDropEvent::Enter(inbound.clone()));
    coord.handle_inbound(InboundDropEvent::Hover { x: 42.0, y: 18.5 });
    assert_eq!(coord.inbound_position(), Some((42.0, 18.5)));
    coord.handle_inbound(InboundDropEvent::Drop(inbound.clone()));
    assert_eq!(coord.take_last_drop(), Some(inbound));
}

#[test]
fn headless_open_present_resize_wake_clipboard_and_poll() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ParentWindow>();
    assert_send_sync::<WakeHandle>();
    let m = NativeMods::default();
    assert_eq!(
        NativeEvent::Wheel(0.0, 1.0, m),
        NativeEvent::Wheel(0.0, 1.0, m)
    );
    assert_eq!(
        NativeEvent::KeyDown {
            key: NativeKey::Enter,
            code: None,
            text: String::new(),
            mods: m,
            repeat: false,
        },
        NativeEvent::KeyDown {
            key: NativeKey::Enter,
            code: None,
            text: String::new(),
            mods: m,
            repeat: false,
        }
    );
    let mut win = NativeWindow::open(ParentWindow::Headless, 64, 64, "test").expect("open");
    assert_eq!(win.scale_factor(), 1.0);
    assert!((win.refresh_hz() - 60.0).abs() < f64::EPSILON);
    assert_eq!(win.raw_surface_handle(), None);
    win.forward_key_to_parent(NativeKey::Space, m, true);
    win.forward_key_to_parent(NativeKey::Space, m, false);
    let wake = win.wake_handle();
    assert!(!win.wait_events_timeout(Some(1)));
    assert!(!win.wait_events_timeout(None));
    wake.wake();
    assert!(
        win.wait_events_timeout(Some(0)),
        "WakeHandle::wake must wake headless wait_events_timeout"
    );
    assert!(
        !win.wait_events_timeout(Some(0)),
        "wake flag must reset after consumption"
    );
    assert!(win.clipboard_set("MORF-OS"));
    assert_eq!(win.clipboard_get().as_deref(), Some("MORF-OS"));
    win.set_keyboard_focus(true);
    win.set_keyboard_focus(false);
    let mut frame = vec![0u8; 64 * 64 * 4];
    for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i & 0xFF) as u8, 0x80, 0x40, 0xFF]);
    }
    win.present_rgba8(64, 64, &frame).expect("present");
    assert_eq!(win.headless_pixels(), Some(frame.as_slice()));
    let mut evs = Vec::new();
    win.poll_events(&mut evs);
    assert!(evs.is_empty());
    win.resize(128, 96);
    assert_eq!(win.size(), (128, 96));
    assert_eq!(win.pixels().map(<[u8]>::len), Some(128 * 96 * 4));
    win.close();
}

#[test]
fn raw_surface_handle_zero_unsafe_ergonomics_and_headless_none() {
    fn assert_traits<T: Copy + Clone + Eq + std::fmt::Debug + Send + Sync>() {}
    assert_traits::<RawSurfaceHandle>();

    let win = NativeWindow::open(ParentWindow::Headless, 32, 32, "headless-handle").expect("open");
    assert_eq!(
        win.raw_surface_handle(),
        None,
        "headless window must not expose a native surface handle"
    );
    win.close();

    let handles = [
        RawSurfaceHandle::Xlib {
            display: 0x1000,
            window: 0x42,
        },
        RawSurfaceHandle::Wayland {
            display: 0x2000,
            surface: 0x3000,
        },
        RawSurfaceHandle::Metal { ns_view: 0xCAFE },
        RawSurfaceHandle::Win32 {
            hinstance: 0x4000,
            hwnd: 0xBEEF,
        },
    ];
    assert_eq!(
        handles[0],
        RawSurfaceHandle::Xlib {
            display: 0x1000,
            window: 0x42
        }
    );
    assert_ne!(handles[0], handles[1]);
    assert_eq!(handles[2], RawSurfaceHandle::Metal { ns_view: 0xCAFE });
    assert_eq!(
        handles[3],
        RawSurfaceHandle::Win32 {
            hinstance: 0x4000,
            hwnd: 0xBEEF
        }
    );
}

#[test]
fn native_window_min_size_hint_does_not_clamp_resize() {
    let mut win = NativeWindow::open(ParentWindow::Headless, 200, 120, "min").expect("open");
    win.set_min_size(Some((160, 96)));
    assert_eq!(win.min_size(), Some((160, 96)));
    win.resize(80, 40);
    assert_eq!(win.size(), (80, 40));
    assert_eq!(win.pixels().map(<[u8]>::len), Some(80 * 40 * 4));
    win.close();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_dlopen_probes_display_libs() {
    assert!(
        morf_os::probe_linux_display_libs().1,
        "expected libxcb.so.1 via dlopen"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_rejects_foreign_surface_without_display() {
    assert_eq!(
        NativeWindow::open(ParentWindow::Wayland(0x1234), 64, 64, "test")
            .expect_err("missing display"),
        WindowError::WindowCreateFailed
    );
    assert_eq!(
        NativeWindow::open(
            ParentWindow::WaylandOnDisplay {
                display: 0,
                surface: 0x1234
            },
            64,
            64,
            "test"
        )
        .expect_err("null display"),
        WindowError::WindowCreateFailed
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_open_handles_headless_env_cleanly() {
    match NativeWindow::open(ParentWindow::Wayland(0), 64, 64, "test") {
        Ok(mut win) => {
            assert!(
                matches!(win.raw_surface_handle(), Some(RawSurfaceHandle::Wayland { display, surface }) if display != 0 && surface != 0)
            );
            let frame = vec![0x80u8; 64 * 64 * 4];
            let _ = win.present_rgba8(64, 64, &frame);
            let mut evs = Vec::new();
            win.poll_events(&mut evs);
            win.resize(32, 32);
            win.close();
        }
        Err(WindowError::LibraryUnavailable(_) | WindowError::DisplayOpenFailed) => {}
        Err(other) => panic!("unexpected Wayland open error: {other:?}"),
    }
}

#[test]
fn parse_uri_list_decodes_rfc2483_file_uris_and_skips_comments() {
    let raw = b"# comment line\r\nfile:///tmp/my%20kick%20%231.wav\r\nhttps://ignored.example/x.wav\nfile://localhost/home/user/caf%C3%A9.mid\r\n\n";
    let parsed = morf_os::dnd::parse_uri_list(raw);
    assert_eq!(
        parsed,
        vec!["/tmp/my kick #1.wav", "/home/user/caf\u{00E9}.mid"]
    );
    assert!(morf_os::dnd::parse_uri_list(&[0xFF, 0xFE]).is_empty());
}

#[test]
fn uri_list_accepts_only_absolute_local_file_paths() {
    let list = b"file://remote.example/tmp/test\nfile://localhost.invalid/tmp/test\nfile://localhost\nfile:/tmp/absolute\nfile://LOCALHOST/tmp/a%20b\nfile:///tmp/incomplete%0\nfile:///tmp/nul%00byte\nfile:///tmp/query?search\nfile:///tmp/hash%23name\n";
    assert_eq!(
        morf_os::dnd::parse_uri_list(list),
        ["/tmp/absolute", "/tmp/a b", "/tmp/hash#name"]
    );
}

#[test]
fn headless_outbound_file_drag_emits_started_and_finished_events_via_poll_events() {
    use morf_os::dnd::{OutboundDragEvent, OutboundDragOutcome};
    use morf_os::{NativeEvent, NativeWindow, ParentWindow};
    let tmp = std::env::temp_dir().join(format!("morf_os_drag_ev_{}.wav", std::process::id()));
    std::fs::write(&tmp, b"RIFF").expect("write temp file");
    let mut win = NativeWindow::open(ParentWindow::Headless, 120, 80, "DragEvents").expect("open");
    win.start_file_drag(vec![tmp.clone()], None)
        .expect("start drag");
    let _ = std::fs::remove_file(&tmp);
    let mut evs = Vec::new();
    win.poll_events(&mut evs);
    assert_eq!(
        evs,
        vec![
            NativeEvent::OutboundDrag(OutboundDragEvent::Started),
            NativeEvent::OutboundDrag(OutboundDragEvent::Finished(OutboundDragOutcome::Copied)),
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a running Wayland compositor and X11 server"]
fn desktop_backends_create_present_and_close_native_windows() {
    use morf_os::native_window::NativeCursor;
    use morf_os::{Backdrop, NativeWindow, ParentWindow, Placement, UserIntent, WindowRequest};

    for parent in [ParentWindow::Wayland(0), ParentWindow::X11(0)] {
        let mut main =
            NativeWindow::open(parent, 240, 120, "MORF desktop smoke").expect("open editor");
        main.present_rgba8(240, 120, &vec![255; 240 * 120 * 4])
            .expect("present editor");
        main.set_cursor(NativeCursor::Grab);
        let request = WindowRequest {
            title: "MORF floating smoke".into(),
            size: (190, 90),
            min_size: (200, 100),
            resizable: true,
            backdrop: Backdrop::Opaque,
            placement: Placement::Centered,
            focus: false,
        };
        let (mut floating, _) = main
            .open_top_level(&request, &UserIntent::from_input(0, 0))
            .expect("open floating window");
        let (width, height) = floating.size();
        let scale = floating.scale_factor();
        assert_eq!(
            (width, height),
            (
                (200.0 * scale).round() as u32,
                (100.0 * scale).round() as u32
            )
        );
        floating
            .present_rgba8(width, height, &vec![255; (width * height * 4) as usize])
            .expect("present floating window");
        let mut events = Vec::new();
        main.poll_events(&mut events);
        floating.poll_events(&mut events);
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, morf_os::NativeEvent::CloseRequested))
        );
    }
}

#[test]
fn headless_set_scale_persists_clamps_and_propagates_to_top_level_children() {
    use morf_os::{Backdrop, NativeWindow, ParentWindow, Placement, UserIntent, WindowRequest};

    let mut owner = NativeWindow::open(ParentWindow::Headless, 600, 450, "Owner").expect("open");
    assert_eq!(owner.scale_factor(), 1.0);
    owner.set_scale(f64::NAN);
    owner.set_scale(-2.0);
    owner.set_scale(0.0);
    assert_eq!(
        owner.scale_factor(),
        1.0,
        "non-finite or non-positive scales must be ignored"
    );
    owner.set_scale(1.5);
    assert_eq!(owner.scale_factor(), 1.5);

    let req = WindowRequest {
        title: "Child".into(),
        size: (400, 300),
        min_size: (200, 150),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: Placement::Centered,
        focus: false,
    };
    let (child, _) = owner
        .open_top_level(&req, &UserIntent::from_input(1, 10))
        .expect("open child");
    assert_eq!(
        child.scale_factor(),
        1.5,
        "child top-level window must inherit owner scale"
    );
    assert_eq!(
        child.size(),
        (600, 450),
        "child physical size must reflect owner 1.5x scale"
    );

    owner.set_scale(0.5);
    let (sub_child, _) = owner
        .open_top_level(&req, &UserIntent::from_input(1, 11))
        .expect("open sub-1x child");
    assert_eq!(
        sub_child.scale_factor(),
        0.5,
        "sub-1x child must inherit 0.5x scale"
    );
    assert_eq!(
        sub_child.size(),
        (200, 150),
        "sub-1x child physical size must match 0.5x scale"
    );

    owner.set_scale(20.0);
    assert_eq!(owner.scale_factor(), 8.0);
    owner.set_scale(0.05);
    assert_eq!(owner.scale_factor(), 0.25);
}
