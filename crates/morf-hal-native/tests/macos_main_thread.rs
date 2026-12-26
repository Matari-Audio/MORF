//! Layer 5 (macOS): true OS main-thread AppKit `NSView` creation, Metal fingerprint parity,
//! warm `MTLBinaryArchive` reload, and `CAMetalLayer` attach/render/detach/offscreen fallback.
//!
//! Uses `harness = false` because Rust's `libtest` always spawns a worker thread for `#[test]`
//! functions even under `--test-threads=1`, whereas AppKit requires `pthread_main_np() != 0`.
#![allow(unsafe_code)]

#[cfg(all(target_os = "macos", feature = "metal-ffi"))]
fn main() {
    use core::ffi::{c_char, c_int, c_void};
    use std::path::PathBuf;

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

    struct CacheDirGuard(PathBuf);
    impl Drop for CacheDirGuard {
        fn drop(&mut self) {
            morf_hal_metal::set_pipeline_cache_dir(None);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample_scene() -> ([GpuPrimitive; 1], [GpuStyle; 1]) {
        (
            [GpuPrimitive {
                rect_px: [16.0, 16.0, 96.0, 64.0],
                kind_flags_radius: 0,
                style_id: 0,
                clip_id: 0,
                payload: 0.0,
            }],
            [GpuStyle {
                fill_linear: [0.2, 0.6, 0.9, 1.0],
                border_linear: [0.0; 4],
                specular_linear: [0.0; 4],
            }],
        )
    }

    fn submit_one_frame(presenter: &mut GpuPresenter, viewport: [u32; 2], label: &str) {
        let (prims, styles) = sample_scene();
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
            .unwrap_or_else(|e| panic!("{label}: submit_frame failed: {e:?}"));
        assert!(
            receipt.hardware_dispatched,
            "{label}: Metal frame must dispatch on hardware"
        );
        presenter
            .finish()
            .unwrap_or_else(|e| panic!("{label}: finish failed: {e:?}"));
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

    // 1. Exact parity between lightweight probe_driver_fingerprint() and live GpuPresenter.
    let probe = GpuPresenter::probe_driver_fingerprint();
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            !gpu_required(),
            "MORF_REQUIRE_GPU=1 set on macOS, but Metal device did not initialize"
        );
        println!("test macos_main_thread_cpu_fallback_when_no_metal ... ok");
        return;
    }

    assert!(
        probe.has_hw_adapter,
        "Metal presenter initialized, so probe_driver_fingerprint must report has_hw_adapter"
    );
    assert_eq!(probe.backend, "metal");
    let presenter_fp = presenter.driver_fingerprint();
    assert_eq!(
        probe.fingerprint, presenter_fp,
        "probe_driver_fingerprint() and GpuPresenter::driver_fingerprint() must match 1:1 on Metal"
    );
    println!("test macos_main_thread_metal_fingerprint_parity ... ok");

    // 2. Attach CAMetalLayer surface -> render while attached -> detach -> offscreen fallback render.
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
    submit_one_frame(&mut presenter, [128, 96], "attached Metal surface render");
    presenter.detach_surface();
    submit_one_frame(
        &mut presenter,
        [128, 96],
        "offscreen Metal render after detach",
    );
    drop(presenter);
    println!("test macos_main_thread_attach_render_detach_offscreen ... ok");

    // 3. Warm MTLBinaryArchive round-trip across two sequential GpuPresenter lifecycles.
    let cache_dir = std::env::temp_dir().join(format!(
        "morf-metal-warm-archive-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&cache_dir);
    std::fs::create_dir_all(&cache_dir).expect("create temp Metal cache dir");
    morf_hal_metal::set_pipeline_cache_dir(Some(Some(cache_dir.clone())));
    let _cache_guard = CacheDirGuard(cache_dir.clone());

    // Lifecycle 1 (cold): compile pipelines and persist `.mtlarc` to disk on Drop.
    {
        let mut cold = GpuPresenter::probe();
        assert_eq!(cold.capabilities().backend, GpuActiveBackend::Metal);
        cold.set_require_gpu(true);
        submit_one_frame(&mut cold, [128, 96], "cold MTLBinaryArchive lifecycle");
    }

    let archive_files: Vec<(PathBuf, u64)> = std::fs::read_dir(&cache_dir)
        .expect("read Metal cache dir")
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let meta = e.metadata().ok()?;
            (path.extension().and_then(|s| s.to_str()) == Some("mtlarc") && meta.len() > 0)
                .then_some((path, meta.len()))
        })
        .collect();
    assert!(
        !archive_files.is_empty(),
        "cold Metal lifecycle must persist a non-empty .mtlarc binary archive in {}",
        cache_dir.display()
    );

    // Lifecycle 2 (warm): reload the persisted `.mtlarc` and draw without SIGTRAP under validation.
    {
        let mut warm = GpuPresenter::probe();
        assert_eq!(warm.capabilities().backend, GpuActiveBackend::Metal);
        #[cfg(any(feature = "metal", feature = "metal-ffi"))]
        {
            let loaded_bytes = warm
                .metal_device_mut()
                .expect("warm MetalDevice must be active")
                .pipeline_cache_loaded_bytes();
            assert!(
                loaded_bytes > 0,
                "warm Metal lifecycle must load persisted .mtlarc bytes from {}, got 0",
                cache_dir.display()
            );
        }
        warm.set_require_gpu(true);
        submit_one_frame(&mut warm, [128, 96], "warm MTLBinaryArchive lifecycle");
    }
    for (path, cold_len) in &archive_files {
        let warm_len = std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("warm archive {} missing after reload: {e}", path.display()))
            .len();
        assert!(
            warm_len >= *cold_len,
            "persisted archive {} shrank after warm reload ({warm_len} < {cold_len})",
            path.display()
        );
    }
    println!("test macos_main_thread_warm_binary_archive_round_trip ... ok");
}

#[cfg(not(all(target_os = "macos", feature = "metal-ffi")))]
fn main() {}
