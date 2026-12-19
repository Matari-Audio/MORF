//! Run on the process main thread. libtest normally puts each test on a worker.
#![forbid(unsafe_code)]

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() {
    use moose_core::editor::{Editor, RawWindowHandle, for_test_params};
    use moose_morf::plugin::PluginEditor;
    use moose_params::DynamicParams;
    use morf::host::View;
    use morf_os::{NativeWindow, ParentWindow, RawSurfaceHandle};
    use std::sync::{Arc, Mutex};
    use std::thread::{ThreadId, current};

    #[derive(Default)]
    struct Visits {
        created: Vec<ThreadId>,
        built: Vec<ThreadId>,
        dropped: Vec<ThreadId>,
    }

    struct Panel(Arc<Mutex<Visits>>);
    impl View for Panel {
        fn build(&mut self, _: &mut morf::Ui) -> morf::El {
            self.0.lock().unwrap().built.push(current().id());
            morf::prelude::text("Embedded editor")
        }
    }
    impl Drop for Panel {
        fn drop(&mut self) {
            self.0.lock().unwrap().dropped.push(current().id());
        }
    }

    #[cfg(target_os = "macos")]
    let root = {
        let main = objc2::MainThreadMarker::new().expect("AppKit main thread");
        let _app = objc2_app_kit::NSApplication::sharedApplication(main);
        ParentWindow::AppKit(0)
    };
    #[cfg(target_os = "windows")]
    let root = ParentWindow::Win32(0);
    let host = NativeWindow::open(root, 640, 400, "Host").expect("native host window");
    if std::env::args().any(|arg| arg == "--surface-recovery") {
        let parent = match host.raw_surface_handle().unwrap() {
            RawSurfaceHandle::Win32 { hwnd, .. } => ParentWindow::Win32(hwnd),
            RawSurfaceHandle::Metal { ns_view } => ParentWindow::AppKit(ns_view),
            _ => panic!("unexpected native handle"),
        };
        check_surface_recovery(parent);
        return;
    }
    let parent = match host.raw_surface_handle().unwrap() {
        RawSurfaceHandle::Win32 { hwnd, .. } => RawWindowHandle::Win32(hwnd as *mut _),
        RawSurfaceHandle::Metal { ns_view } => RawWindowHandle::AppKit(ns_view as *mut _),
        _ => panic!("unexpected native handle"),
    };
    let visits = Arc::new(Mutex::new(Visits::default()));
    let record = visits.clone();
    let mut editor = PluginEditor::new("Child", (320, 180), (160, 90), move |_| {
        record.lock().unwrap().created.push(current().id());
        Panel(record.clone())
    });
    let owner = current().id();
    for pass in 1..=2 {
        let context = for_test_params(Arc::new(DynamicParams::<0>::new()));
        editor.open(parent, context);
        assert!(editor.is_open());
        assert_eq!(visits.lock().unwrap().created, vec![owner; pass]);
        assert!(editor.set_visible(false));
        let before = visits.lock().unwrap().built.len();
        assert!(editor.set_size(360, 200));
        editor.on_timer();
        assert_eq!(visits.lock().unwrap().built.len(), before);
        assert!(editor.set_visible(true));
        editor.on_timer();
        editor.close();
        assert!(!editor.is_open());
        let log = visits.lock().unwrap();
        assert!(log.built.len() > before && log.built.iter().all(|id| *id == owner));
        assert_eq!(log.dropped, vec![owner; pass]);
    }
    println!("Two editor lifetimes completed on the native host thread");
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn check_surface_recovery(parent: morf_os::ParentWindow) {
    use morf::prelude::*;
    struct Panel(Option<morf::Image>);
    impl morf::host::View for Panel {
        fn changed(&mut self) -> bool {
            true
        }
        fn build(&mut self, _: &mut Ui) -> El {
            // A nine-slice wider than the maximum atlas forces a single CPU frame.
            if let Some(img) = self.0.take() {
                image(img).nine_slice([4.; 4]).size(120., 80.)
            } else {
                block(120., 80.).fill(Color::oklch(0.6, 0.1, 130.))
            }
        }
    }
    let image = morf::Image::from_rgba(8224, 16, vec![255; 8224 * 16 * 4]).unwrap();
    let mut ed =
        moose_morf::MorfEditor::open(parent, 200, 96, 1., "Recovery", Panel(Some(image))).unwrap();
    assert!(ed.gpu_surface_attached());
    assert!(ed.tick(1. / 60.).unwrap());
    assert_eq!(ed.fallback_counts().encode.iter().sum::<u64>(), 1);
    assert!(!ed.gpu_surface_attached());
    assert!(ed.pixmap().data().chunks_exact(4).any(|px| px == [255; 4]));
    assert!(ed.tick(1. / 60.).unwrap());
    assert!(ed.gpu_surface_attached());
    assert!(ed.last_gpu_receipt().unwrap().hardware_dispatched);
    println!("Attached GPU, software frame, GPU presentation resumed");
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() {}
