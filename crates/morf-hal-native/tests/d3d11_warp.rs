//! Layer 4 (Windows): real D3D11 WARP surface attach -> render -> resize -> detach -> offscreen
//! fallback under `ID3D11Debug` / `IDXGIDebug`.
#![cfg(all(target_os = "windows", feature = "d3d11-ffi"))]
#![allow(unsafe_code)]

use core::ffi::c_void;
use core::ptr::null_mut;

use morf_hal_native::ffi_executors::{NativeSurface, PresentConfig};
use morf_hal_native::{
    FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter, GpuPrimitive, GpuStyle, gpu_required,
};

type Hwnd = *mut c_void;
type Hinstance = *mut c_void;
type Hmenu = *mut c_void;

const WS_POPUP: u32 = 0x8000_0000;

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: Hwnd,
        h_menu: Hmenu,
        h_instance: Hinstance,
        lp_param: *mut c_void,
    ) -> Hwnd;
    fn DestroyWindow(h_wnd: Hwnd) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> Hinstance;
}

struct HiddenHwndGuard {
    hwnd: Hwnd,
    hinstance: Hinstance,
}

impl HiddenHwndGuard {
    fn new(width: i32, height: i32) -> Self {
        let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let title: Vec<u16> = "MORF D3D11 WARP Test\0".encode_utf16().collect();
        // SAFETY: `GetModuleHandleW(NULL)` returns the current module's `HINSTANCE`.
        let hinstance = unsafe { GetModuleHandleW(core::ptr::null()) };
        // SAFETY: `"STATIC"` is a built-in Win32 window class; window is created hidden (no WS_VISIBLE).
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                width,
                height,
                null_mut(),
                null_mut(),
                hinstance,
                null_mut(),
            )
        };
        assert!(
            !hwnd.is_null(),
            "CreateWindowExW(STATIC) returned null HWND"
        );
        Self { hwnd, hinstance }
    }
}

impl Drop for HiddenHwndGuard {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            // SAFETY: `self.hwnd` was created by `CreateWindowExW` on this thread and is destroyed once.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn submit_rect_frame(presenter: &mut GpuPresenter, viewport: [u32; 2], label: &str) {
    let prims = [GpuPrimitive {
        rect_px: [
            8.0,
            8.0,
            (viewport[0].saturating_sub(16)) as f32,
            (viewport[1].saturating_sub(16)) as f32,
        ],
        kind_flags_radius: 0,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let styles = [GpuStyle {
        fill_linear: [0.15, 0.55, 0.85, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let receipt = presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport,
            clear_color: Some([0.05, 0.05, 0.08, 1.0]),
            shaders: &[],
        })
        .unwrap_or_else(|e| panic!("{label}: submit_frame failed: {e:?}"));
    assert!(
        receipt.hardware_dispatched,
        "{label}: D3D11 frame must dispatch on hardware/WARP device"
    );
    presenter
        .finish()
        .unwrap_or_else(|e| panic!("{label}: finish failed: {e:?}"));
}

#[test]
fn d3d11_warp_attach_render_resize_detach_offscreen_clean_teardown_under_d3d_debug() {
    let win = HiddenHwndGuard::new(128, 96);

    let probe = GpuPresenter::probe_driver_fingerprint();
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            !gpu_required(),
            "MORF_REQUIRE_GPU=1 set on Windows, but D3D11 device did not initialize"
        );
        return;
    }

    assert_eq!(presenter.capabilities().backend, GpuActiveBackend::D3d11);
    assert_eq!(probe.backend, "d3d11");
    assert_eq!(
        probe.fingerprint,
        presenter.driver_fingerprint(),
        "probe_driver_fingerprint() and GpuPresenter::driver_fingerprint() must match on D3D11"
    );

    presenter.set_require_gpu(true);
    presenter.set_present_config(Some(PresentConfig {
        direct: false,
        dither: false,
        bloom_intensity: 0.0,
        ..PresentConfig::default()
    }));

    // 1. Attach swapchain surface to hidden HWND and render at 128x96.
    presenter
        .attach_surface(
            NativeSurface::Win32 {
                hinstance: win.hinstance as usize,
                hwnd: win.hwnd as usize,
            },
            128,
            96,
        )
        .expect("attach D3D11 swapchain to hidden Win32 HWND");
    submit_rect_frame(&mut presenter, [128, 96], "D3D11 attached 128x96");

    // 2. Resize swapchain/target by submitting a larger viewport (160x112).
    submit_rect_frame(&mut presenter, [160, 112], "D3D11 attached resize 160x112");

    // 3. Detach swapchain and verify offscreen render fallback continues cleanly.
    presenter.detach_surface();
    submit_rect_frame(
        &mut presenter,
        [128, 96],
        "D3D11 offscreen fallback after detach",
    );

    // 4. Drop presenter before destroying HWND so ID3D11Debug / IDXGIDebug teardown runs cleanly.
    drop(presenter);
    drop(win);
}
