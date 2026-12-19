//! Layer 5 (macOS): true OS main-thread AppKit `NSView` creation + `CAMetalLayer` attach/detach/submit.
//!
//! Uses `harness = false` because Rust's `libtest` always spawns a worker thread for `#[test]`
//! functions even under `--test-threads=1`, whereas AppKit requires `pthread_main_np() != 0`.
#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
fn main() {
    use core::ffi::{c_char, c_int, c_void};

    use morf_hal_native::ffi_executors::{NativeSurface, PresentConfig};
    use morf_hal_native::{
        FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter, GpuPrimitive, GpuStyle, gpu_required,
    };

    type Id = *mut c_void;
    type Sel = *mut c_void;

    const RTLD_NOW_LOCAL: c_int = 0x2 | 0x4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe extern "C" {
        fn pthread_main_np() -> c_int;
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    struct DlGuard(*mut c_void);
    impl Drop for DlGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `dlopen` and is closed once.
                unsafe {
                    let _ = dlclose(self.0);
                }
            }
        }
    }

    struct NsViewGuard(Id);
    impl Drop for NsViewGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was retained by `[NSView alloc]` and is released once on Drop.
                unsafe {
                    let release_fn: unsafe extern "C" fn(Id, Sel) =
                        core::mem::transmute(objc_msgSend as *const ());
                    release_fn(self.0, sel_registerName(c"release".as_ptr()));
                }
            }
        }
    }

    // SAFETY: `pthread_main_np` is a pure POSIX/Darwin query with no preconditions.
    let is_main = unsafe { pthread_main_np() } != 0;
    assert!(
        is_main,
        "macos_main_thread harness=false binary must execute on the Darwin main thread"
    );

    // SAFETY: Loads system AppKit with `RTLD_NOW | RTLD_LOCAL` so `NSView` class is registered.
    let appkit = unsafe {
        dlopen(
            c"/System/Library/Frameworks/AppKit.framework/AppKit".as_ptr(),
            RTLD_NOW_LOCAL,
        )
    };
    assert!(!appkit.is_null(), "failed to dlopen AppKit.framework");
    let _appkit_guard = DlGuard(appkit);

    // SAFETY: On the macOS main thread, `[[NSView alloc] initWithFrame:]` creates an offscreen view.
    let view: Id = unsafe {
        let ns_view_cls = objc_getClass(c"NSView".as_ptr());
        assert!(!ns_view_cls.is_null(), "NSView class unavailable");
        let alloc_fn: unsafe extern "C" fn(Id, Sel) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let init_fn: unsafe extern "C" fn(Id, Sel, CGRect) -> Id =
            core::mem::transmute(objc_msgSend as *const ());
        let raw = alloc_fn(ns_view_cls, sel_registerName(c"alloc".as_ptr()));
        assert!(!raw.is_null(), "[NSView alloc] returned null");
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 128.0,
                height: 96.0,
            },
        };
        init_fn(raw, sel_registerName(c"initWithFrame:".as_ptr()), frame)
    };
    assert!(!view.is_null(), "[NSView initWithFrame:] returned null");
    let _view_guard = NsViewGuard(view);

    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            !gpu_required(),
            "MORF_REQUIRE_GPU=1 set on macOS, but Metal device did not initialize"
        );
    } else {
        presenter.set_require_gpu(true);
        presenter.set_present_config(Some(PresentConfig {
            direct: false,
            dither: false,
            bloom_intensity: 0.0,
            ..PresentConfig::default()
        }));
        presenter
            .attach_surface(
                NativeSurface::Metal {
                    ns_view: view as usize,
                },
                128,
                96,
            )
            .expect("attach Metal surface to main-thread NSView");

        let prims = [GpuPrimitive {
            rect_px: [16.0, 16.0, 96.0, 64.0],
            kind_flags_radius: 0,
            style_id: 0,
            clip_id: 0,
            payload: 0.0,
        }];
        let styles = [GpuStyle {
            fill_linear: [0.2, 0.6, 0.9, 1.0],
            border_linear: [0.0; 4],
            specular_linear: [0.0; 4],
        }];
        // SAFETY: the main-thread NSView retains the attached CAMetalLayer
        // until detach. The three selectors below are zero-argument getters.
        let layer = unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id =
                core::mem::transmute(objc_msgSend as *const ());
            get(view, sel_registerName(c"layer".as_ptr()))
        };
        assert!(!layer.is_null());
        let layer_flag = |name: &core::ffi::CStr| {
            // SAFETY: Objective-C BOOL uses the low byte on both Darwin ABIs.
            unsafe {
                let get: unsafe extern "C" fn(Id, Sel) -> u8 =
                    core::mem::transmute(objc_msgSend as *const ());
                get(layer, sel_registerName(name.as_ptr())) != 0
            }
        };
        assert!(layer_flag(c"allowsNextDrawableTimeout"));
        for viewport in [[128, 96], [160, 112], [128, 96]] {
            let receipt = presenter
                .submit_frame(&GpuFrame {
                    damage: FrameDamage::Full,
                    prims: &prims,
                    styles: &styles,
                    atlas_uploads: &[],
                    viewport,
                    clear_color: Some([0.0; 4]),
                    shaders: &[],
                })
                .expect("attached Metal submit");
            assert!(receipt.hardware_dispatched);
            assert!(!layer_flag(c"presentsWithTransaction"));
        }
        presenter.finish().expect("finish attached Metal frames");
        presenter.detach_surface();
        let receipt = presenter
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: &prims,
                styles: &styles,
                atlas_uploads: &[],
                viewport: [128, 96],
                clear_color: Some([0.0; 4]),
                shaders: &[],
            })
            .expect("offscreen Metal submit after detach");
        assert!(
            receipt.hardware_dispatched,
            "Metal frame must dispatch on hardware"
        );
        presenter.finish().expect("Metal finish");
    }

    println!("test macos_main_thread_open_and_metal_surface_contract ... ok");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
