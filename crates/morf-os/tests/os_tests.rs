#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
use morf_os::WindowError;
use morf_os::dnd::{
    DRAG_PREVIEW_SIZE, DragCoordinator, DragError, DragPreview, DropData, DropEffect,
    HeadlessDragPort, InboundDropEvent, OutboundDragSpec,
};
use morf_os::{
    NativeEvent, NativeKey, NativeMods, NativeWindow, ParentWindow, RawSurfaceHandle, WakeHandle,
};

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

#[test]
fn headless_clipboard_image_read_respects_byte_cap_and_async_jobs() {
    use morf_os::{
        ClipboardImage, ClipboardImageJob, ClipboardImageOutcome, ClipboardImagePoll,
        ClipboardImageResponse,
    };

    let mut win = NativeWindow::open(ParentWindow::Headless, 120, 80, "ClipImg").expect("open");

    // 1. Default headless clipboard image is Empty (never touches text clipboard).
    win.clipboard_set("hello text");
    match win.request_clipboard_image() {
        ClipboardImageResponse::Ready(outcome) => assert_eq!(outcome, ClipboardImageOutcome::Empty),
        ClipboardImageResponse::Pending(_) => panic!("headless sync image must not pend"),
    }
    assert_eq!(win.clipboard_get().as_deref(), Some("hello text"));

    // 2. Populated PNG returns Image within cap and Oversized when exceeding custom limit.
    let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    win.set_headless_clipboard_image(Some(ClipboardImage::Png(png.clone())));
    match win.request_clipboard_image() {
        ClipboardImageResponse::Ready(outcome) => {
            assert_eq!(
                outcome,
                ClipboardImageOutcome::Image(ClipboardImage::Png(png))
            );
        }
        ClipboardImageResponse::Pending(_) => panic!("expected sync ready"),
    }
    match win.request_clipboard_image_with_limit(4) {
        ClipboardImageResponse::Ready(outcome) => {
            assert_eq!(outcome, ClipboardImageOutcome::Oversized { limit_bytes: 4 });
        }
        ClipboardImageResponse::Pending(_) => panic!("expected sync oversized"),
    }

    // 3. Async headless job polls Pending -> Ready and reports Failed on worker disconnect.
    let (tx, rx) = std::sync::mpsc::channel();
    win.set_headless_pending_clipboard_image(Some(rx));
    let job = match win.request_clipboard_image() {
        ClipboardImageResponse::Pending(j) => j,
        ClipboardImageResponse::Ready(o) => panic!("expected pending job, got {o:?}"),
    };
    assert_eq!(job.try_poll(), ClipboardImagePoll::Pending);
    tx.send(ClipboardImageOutcome::Unsupported).expect("send");
    assert_eq!(
        job.try_poll(),
        ClipboardImagePoll::Ready(ClipboardImageOutcome::Unsupported)
    );

    let (tx_drop, rx_drop) = std::sync::mpsc::channel::<ClipboardImageOutcome>();
    let dropped_job = ClipboardImageJob::from_receiver(rx_drop);
    drop(tx_drop);
    assert!(matches!(
        dropped_job.try_poll(),
        ClipboardImagePoll::Ready(ClipboardImageOutcome::Failed(_))
    ));
}
