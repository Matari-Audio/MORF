//! Live Vulkan suites for the uber-shader effects (OKLab ramps, SDF arcs, erf shadows), the HDR
//! bloom/present chain, and swapchain lifecycle. Oracles come from the inputs (baked ramp rows, arc
//! geometry from `unpack_arc`, sRGB OETF), never from the shader code. Without a Vulkan 1.3 hardware
//! adapter the GPU suites skip, unless `MORF_REQUIRE_GPU=1` makes a missing adapter a failure.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#![allow(unsafe_code)] // dlopen'd Xlib calls in the live swapchain test only.

use core::f32::consts::{PI, TAU};
use morf_gpu::{ColorRampAtlas, ColorStop, RAMP_WIDTH};
use morf_hal_native::ffi_executors::*;
use morf_hal_native::*;
use morf_theme::LinearRgba;

fn live() -> Option<GpuPresenter> {
    let p = GpuPresenter::probe();
    if p.capabilities().backend == GpuActiveBackend::Vulkan {
        return Some(p);
    }
    assert!(
        std::env::var_os("MORF_REQUIRE_GPU").is_none(),
        "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
    );
    // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 asserts above.
    eprintln!("no Vulkan 1.3 hardware adapter: live suite skipped");
    None
}

fn render(
    p: &mut GpuPresenter,
    prims: &[GpuPrimitive],
    styles: &[GpuStyle],
    ups: &[AtlasUploadDesc<'_>],
    viewport: [u32; 2],
) -> Vec<[f32; 4]> {
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims,
        styles,
        atlas_uploads: ups,
        viewport,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(
        p.submit_frame(&frame)
            .expect("gpu frame")
            .hardware_dispatched
    );
    p.vulkan_device_mut()
        .expect("device")
        .read_target_linear()
        .expect("readback")
}

fn solid(fill: [f32; 4]) -> GpuStyle {
    GpuStyle {
        fill_linear: fill,
        ..GpuStyle::default()
    }
}

#[test]
fn oklab_ramp_gradients_match_baked_color_ramp_rows() {
    let Some(mut p) = live() else { return };
    let ramp = AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP);
    p.register_atlas(ramp).expect("ramp atlas");
    let mut ramps = ColorRampAtlas::new();
    let _pad = ramps.bake_ramp(&[ColorStop::new(0.0, LinearRgba::new(0.0, 0.0, 0.0, 1.0))]);
    let row = ramps.bake_ramp(&[
        ColorStop::new(0.0, LinearRgba::new(1.0, 0.1, 0.0, 1.0)),
        ColorStop::new(0.4, LinearRgba::new(0.1, 0.9, 0.2, 1.0)),
        ColorStop::new(1.0, LinearRgba::new(0.05, 0.1, 1.0, 1.0)),
    ]);
    assert!(
        row > 0,
        "a non-zero row proves the row index is decoded, not assumed"
    );
    let baked: Vec<[f32; 4]> = ramps.row_pixels(row).expect("row").to_vec();
    let mut scratch = Vec::new();
    let ups = ramp_atlas_uploads(&mut ramps, ramp.id, &mut scratch);
    let (w, h) = (160u32, 72u32);
    let (hrect, vrect) = ([4.0f32, 4.0, 100.0, 24.0], [120.0f32, 4.0, 24.0, 64.0]);
    let grad = |rect, dir: u32| GpuPrimitive {
        rect_px: rect,
        style_id: 0,
        payload: (1 + row * 4 + dir) as f32,
        ..GpuPrimitive::default()
    };
    let gpu = render(
        &mut p,
        &[grad(hrect, 0), grad(vrect, 1)],
        &[solid([0.0; 4])],
        &ups,
        [w, h],
    );
    // Oracle: linear interpolation of the baked row at t = (pixel centre - origin) / extent, premultiplied (alpha 1).
    let sample = |t: f32| {
        let x = t.clamp(0.0, 1.0) * (RAMP_WIDTH - 1) as f32;
        let (i, f) = (x.floor() as usize, x.fract());
        let j = (i + 1).min(RAMP_WIDTH - 1);
        core::array::from_fn::<f32, 4, _>(|c| baked[i][c] + (baked[j][c] - baked[i][c]) * f)
    };
    let mut max_err = 0.0f32;
    for (rect, axis) in [(hrect, 0usize), (vrect, 1)] {
        for y in rect[1] as u32..(rect[1] + rect[3]) as u32 {
            for x in rect[0] as u32..(rect[0] + rect[2]) as u32 {
                let pos = [x as f32 + 0.5, y as f32 + 0.5];
                let want = sample((pos[axis] - rect[axis]) / rect[axis + 2]);
                let got = gpu[(y * w + x) as usize];
                max_err = got
                    .iter()
                    .zip(&want)
                    .map(|(a, b)| (a - b).abs())
                    .fold(max_err, f32::max);
            }
        }
    }
    let first = |rect: [f32; 4]| gpu[(rect[1] as u32 * w + rect[0] as u32) as usize];
    eprintln!(
        "ramp row {row}: horizontal start {:?}, vertical start {:?}, max |err| vs baked = {max_err:.5}",
        first(hrect),
        first(vrect)
    );
    assert!(
        max_err < 0.01,
        "GPU ramp deviates from the baked OKLab row by {max_err}"
    );
    let solid_px = render(
        &mut p,
        &[GpuPrimitive {
            rect_px: hrect,
            ..GpuPrimitive::default()
        }],
        &[solid([0.3, 0.2, 0.1, 1.0])],
        &[],
        [w, h],
    );
    assert!(
        solid_px[(10 * w + 50) as usize]
            .iter()
            .zip([0.3, 0.2, 0.1, 1.0])
            .all(|(a, b)| (a - b).abs() < 2e-3),
        "payload 0 stays a solid fill"
    );
}

#[test]
fn sdf_arc_ring_with_round_caps_covers_the_ring_and_nothing_else() {
    let Some(mut p) = live() else { return };
    let (w, h, rect) = (80u32, 80u32, [8.0f32, 8.0, 64.0, 64.0]);
    let hdr = [2.5f32, 0.6, 0.1, 1.0];
    let prim = GpuPrimitive::arc(rect, -0.75 * PI, 1.5 * PI, 6.0, true, 0, 0);
    let (start, sweep, thick, caps) = prim.unpack_arc();
    assert!(caps);
    let gpu = render(&mut p, &[prim], &[solid(hdr)], &[], [w, h]);
    let (rb, centre) = (
        thick.max(1.0) * 0.5,
        [rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5],
    );
    let ra = rect[2].min(rect[3]) * 0.5 - rb;
    let end = [
        centre[0] + ra * (start + sweep).cos(),
        centre[1] + ra * (start + sweep).sin(),
    ];
    let (mut inside, mut outside, mut cap) = (0, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5 - centre[0], y as f32 + 0.5 - centre[1]);
            let rel = (py.atan2(px) - start).rem_euclid(TAU);
            let (radial, on_sweep) = ((px.hypot(py) - ra).abs(), rel > 0.05 && rel < sweep - 0.05);
            let cap_d = (x as f32 + 0.5 - end[0]).hypot(y as f32 + 0.5 - end[1]);
            let start_d = (px - ra * start.cos()).hypot(py - ra * start.sin());
            let g = gpu[(y * w + x) as usize];
            if on_sweep && radial < rb - 1.0 {
                inside += 1;
                assert!(
                    (g[3] - 1.0).abs() < 2e-3
                        && g.iter().zip(hdr).all(|(a, b)| (a - b).abs() < 0.01),
                    "ring pixel ({x}, {y}): {g:?}"
                );
            } else if radial > rb + 1.0
                || (!on_sweep && cap_d > rb + 1.0 && start_d > rb + 1.0 && rel > sweep + 0.05)
            {
                outside += 1;
                assert!(
                    g[3] < 1e-3,
                    "pixel ({x}, {y}) outside the arc is covered: {g:?}"
                );
            }
            // Round caps: past the end angle but within the cap disc.
            if rel > sweep && rel < sweep + 0.3 && cap_d < rb - 1.0 {
                cap += 1;
                assert!(g[3] > 0.99, "round cap pixel ({x}, {y}): {g:?}");
            }
        }
    }
    eprintln!("arc: {inside} ring px at HDR {hdr:?}, {outside} transparent px, {cap} round-cap px");
    assert!(inside > 500 && outside > 2000 && cap > 0);
}

#[test]
fn analytical_erf_shadow_falls_off_monotonically() {
    let Some(mut p) = live() else { return };
    let (w, h) = (128u32, 96u32);
    let (rect, sigma) = ([16.0f32, 12.0, 96.0, 72.0], 6.0f32);
    let (cx, cy_f, hx, hy) = (
        rect[0] + rect[2] * 0.5,
        rect[1] + rect[3] * 0.5,
        rect[2] * 0.5,
        rect[3] * 0.5,
    );
    let drop_st = GpuStyle {
        fill_linear: [0.0, 0.0, 0.0, 1.0],
        border_linear: [cx, cy_f, hx - 3.0 * sigma, hy - 3.0 * sigma],
        specular_linear: [8.0; 4],
    };
    let drop = GpuPrimitive::shadow(rect, sigma, false, 0, 0);
    let gpu = render(&mut p, &[drop], &[drop_st], &[], [w, h]);
    let cy = cy_f as u32;
    let row: Vec<f32> = (0..w).map(|x| gpu[(cy * w + x) as usize][3]).collect();
    let mid = cx as usize;
    let (left, right) = (
        &row[rect[0] as usize..mid],
        &row[mid..(rect[0] + rect[2]) as usize],
    );
    assert!(
        left.windows(2).all(|p| p[1] >= p[0] - 1e-3),
        "rising edge must be monotonic: {left:?}"
    );
    assert!(
        right.windows(2).all(|p| p[1] <= p[0] + 1e-3),
        "falling edge must be monotonic: {right:?}"
    );
    let penumbra = row.iter().filter(|&&a| a > 0.02 && a < 0.98).count();
    // The 4-node Gauss-Legendre y integral peaks ~4% under 1.0 at sigma = 6 px.
    assert!(
        row[mid] > 0.93 && row[rect[0] as usize] < 0.05 && penumbra as f32 >= 2.0 * 2.0 * sigma,
        "soft falloff over ~4 sigma per side: {row:?}"
    );
    for d in 0..40usize {
        assert!(
            (row[mid - 1 - d] - row[mid + d]).abs() < 2e-3,
            "shadow must be symmetric"
        );
    }
    let inset_st = [
        GpuStyle {
            fill_linear: [0.0, 0.0, 0.0, 1.0],
            border_linear: [cx, cy_f, hx, hy],
            specular_linear: [8.0; 4],
        },
        GpuStyle {
            fill_linear: [8.0; 4],
            ..GpuStyle::default()
        },
    ];
    let inset = render(
        &mut p,
        &[GpuPrimitive::shadow(rect, sigma, true, 0, 0)],
        &inset_st,
        &[],
        [w, h],
    );
    let (edge, centre_px) = (
        inset[(cy * w + rect[0] as u32 + 1) as usize][3],
        inset[(cy * w + mid as u32) as usize][3],
    );
    eprintln!(
        "erf shadow: drop centre {:.3}, rect-edge {:.3}, {penumbra} penumbra px; inset edge {edge:.3} centre {centre_px:.3}",
        row[mid], row[rect[0] as usize]
    );
    assert!(
        edge > 0.3 && centre_px <= 1.0 - row[mid] + 0.01,
        "inset shadow (1 - drop profile) darkens the inner edge only"
    );
}

fn srgb8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    ((if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }) * 255.0)
        .round() as u8
}

#[test]
fn hdr_bloom_present_produces_a_glow_halo_outside_emissive_geometry() {
    let Some(mut p) = live() else { return };
    let (w, h, quad) = (128u32, 128u32, [48.0f32, 48.0, 32.0, 32.0]);
    let prims = [
        GpuPrimitive {
            rect_px: [0.0, 0.0, w as f32, h as f32],
            ..GpuPrimitive::default()
        },
        GpuPrimitive {
            rect_px: quad,
            style_id: 1,
            ..GpuPrimitive::default()
        },
    ];
    let base = [0.2f32, 0.5, 0.8, 1.0];
    let styles = [solid([0.0, 0.0, 0.0, 1.0]), solid(base)];
    let present = |p: &mut GpuPresenter, styles: &[GpuStyle], cfg: PresentConfig| {
        p.set_present_config(Some(cfg));
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles,
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        assert!(
            p.submit_frame(&frame)
                .expect("present frame")
                .hardware_dispatched
        );
        p.vulkan_device_mut()
            .expect("device")
            .read_present_rgba8()
            .expect("present readback")
    };
    let px = |img: &[u8], x: u32, y: u32| {
        let i = ((y * w + x) * 4) as usize;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    };
    let plain = PresentConfig {
        bloom_intensity: 0.0,
        dither: false,
        ..PresentConfig::default()
    };
    // Without bloom the present pass is exactly the sRGB OETF of the linear fill (+-1 LSB).
    let img = present(&mut p, &styles, plain);
    let got = px(&img, 60, 60);
    assert!(
        base[..3]
            .iter()
            .zip(got)
            .all(|(&c, g)| (i16::from(srgb8(c)) - i16::from(g)).abs() <= 1)
            && got[3] == 255,
        "present {got:?} vs sRGB {:?}",
        base.map(srgb8)
    );

    let hdr = [solid([0.0, 0.0, 0.0, 1.0]), solid([3.0, 0.5, 0.2, 1.0])];
    let bloom = PresentConfig {
        bloom_intensity: 0.6,
        bloom_threshold: 1.0,
        ..plain
    };
    let (dark, glow) = (present(&mut p, &hdr, plain), present(&mut p, &hdr, bloom));
    let ring = |img: &[u8], d: u32| px(img, (quad[0] + quad[2]) as u32 + d, 64)[0];
    let halo: Vec<u8> = (1..16).map(|d| ring(&glow, d)).collect();
    eprintln!(
        "bloom halo red (1..16 px right of the quad): {halo:?}; without bloom: {:?}",
        (1..16).map(|d| ring(&dark, d)).collect::<Vec<_>>()
    );
    assert!(
        (1..16).all(|d| ring(&dark, d) == 0),
        "no glow without bloom"
    );
    assert!(
        halo[1] >= 16 && halo[1] > halo[12],
        "measurable, decaying halo outside the emissive quad"
    );
    assert_eq!(
        px(&glow, 64, 64)[0],
        255,
        "emissive core rolls off to full red"
    );
    let cold = present(&mut p, &styles, bloom);
    assert_eq!(ring(&cold, 4), 0, "fills below the threshold never bloom");
    p.set_present_config(None);
}

#[test]
fn surface_attach_rejects_invalid_handles_and_stays_offscreen() {
    let mut cpu = GpuPresenter::probe_with_filter(&AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..AdapterFilter::default()
    });
    assert!(
        cpu.attach_surface(
            NativeSurface::Xlib {
                display: 1,
                window: 1
            },
            64,
            64
        )
        .is_err(),
        "CPU fallback has no swapchain"
    );
    cpu.detach_surface();
    let Some(mut p) = live() else { return };
    assert!(matches!(
        p.attach_surface(
            NativeSurface::Xlib {
                display: 0,
                window: 0
            },
            64,
            64
        ),
        Err(FfiError::Backend(_))
    ));
    assert!(matches!(
        p.attach_surface(
            NativeSurface::Wayland {
                display: 0,
                surface: 7
            },
            64,
            64
        ),
        Err(FfiError::Backend(_))
    ));
    assert!(matches!(
        p.attach_surface(NativeSurface::Metal { ns_view: 1 }, 64, 64),
        Err(FfiError::Backend(_))
    ));
    assert!(matches!(
        p.attach_surface(
            NativeSurface::Win32 {
                hinstance: 1,
                hwnd: 1
            },
            64,
            64
        ),
        Err(FfiError::Backend(_))
    ));
    assert!(matches!(
        p.attach_surface(
            NativeSurface::Xlib {
                display: 1,
                window: 1
            },
            0,
            64
        ),
        Err(FfiError::InvalidDimensions { .. })
    ));
    p.detach_surface();
    p.detach_surface();
    let dev = p.vulkan_device_mut().expect("device");
    assert!(dev.swapchain_status().is_none());
    let r = p.submit_quads(
        &[GpuPrimitive {
            rect_px: [0.0, 0.0, 8.0, 8.0],
            ..GpuPrimitive::default()
        }],
        &[solid([1.0; 4])],
        32,
        32,
    );
    assert!(
        r.hardware_dispatched && p.capabilities().backend == GpuActiveBackend::Vulkan,
        "failed attaches leave the device usable"
    );
}

/// Minimal Xlib through dlopen (no link-time X11 dependency).
struct Xlib {
    lib: *mut core::ffi::c_void,
    dpy: *mut core::ffi::c_void,
}
unsafe extern "C" {
    fn dlopen(f: *const core::ffi::c_char, flags: i32) -> *mut core::ffi::c_void;
    fn dlsym(h: *mut core::ffi::c_void, s: *const core::ffi::c_char) -> *mut core::ffi::c_void;
}
impl Xlib {
    fn sym<T: Copy>(&self, name: &core::ffi::CStr) -> T {
        // SAFETY: test-only; `T` is the documented Xlib signature of `name`, a non-null exported symbol.
        unsafe {
            let s = dlsym(self.lib, name.as_ptr());
            assert!(!s.is_null(), "{name:?}");
            core::mem::transmute_copy(&s)
        }
    }
    fn open() -> Option<Self> {
        std::env::var_os("DISPLAY")?;
        // SAFETY: test-only dlopen of the system Xlib.
        let lib = unsafe { dlopen(c"libX11.so.6".as_ptr(), 2) };
        if lib.is_null() {
            return None;
        }
        let mut x = Self {
            lib,
            dpy: core::ptr::null_mut(),
        };
        let open: unsafe extern "C" fn(*const core::ffi::c_char) -> *mut core::ffi::c_void =
            x.sym(c"XOpenDisplay");
        // SAFETY: XOpenDisplay(NULL) opens $DISPLAY.
        x.dpy = unsafe { open(core::ptr::null()) };
        (!x.dpy.is_null()).then_some(x)
    }
    fn close(&self, win: u64) {
        let x = self;
        let destroy: unsafe extern "C" fn(*mut core::ffi::c_void, u64) -> i32 =
            x.sym(c"XDestroyWindow");
        let close: unsafe extern "C" fn(*mut core::ffi::c_void) -> i32 = x.sym(c"XCloseDisplay");
        // SAFETY: the surface was destroyed by detach; window and display are destroyed once.
        unsafe {
            destroy(x.dpy, win);
            close(x.dpy);
        }
    }
    fn sync(&self) {
        let sync: unsafe extern "C" fn(*mut core::ffi::c_void, i32) -> i32 = self.sym(c"XSync");
        // SAFETY: live display.
        unsafe { sync(self.dpy, 0) };
    }
}

#[test]
fn xlib_swapchain_presents_resizes_and_detaches() {
    let Some(mut p) = live() else { return };
    if !p
        .vulkan_device_mut()
        .is_some_and(|d| d.supports_presentation())
    {
        // silent-skip-ok: presentation needs VK_KHR_surface/swapchain and an X display; headless GPU hosts lack them.
        eprintln!("no VK_KHR_surface/VK_KHR_swapchain: skipped");
        return;
    }
    let Some(x) = Xlib::open() else {
        // silent-skip-ok: no X display (headless CI); the offscreen suites above still cover the device.
        eprintln!("no X display: live swapchain skipped");
        return;
    };
    let root: unsafe extern "C" fn(*mut core::ffi::c_void) -> u64 = x.sym(c"XDefaultRootWindow");
    let create: unsafe extern "C" fn(
        *mut core::ffi::c_void,
        u64,
        i32,
        i32,
        u32,
        u32,
        u32,
        u64,
        u64,
    ) -> u64 = x.sym(c"XCreateSimpleWindow");
    // Initial size 180x120 (divisible by 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60) avoids fractional-scale
    // rounding (1.25x/1.5x/2x) on Wayland compositors over XWayland, where 160/1.5=106.67 rounds to 161px
    // asynchronously after the first present.
    // SAFETY: live display; the root window belongs to it.
    let win = unsafe { create(x.dpy, root(x.dpy), 0, 0, 180, 120, 0, 0, 0) };
    // Override-redirect: a tiling window manager (niri over XWayland) would otherwise resize the window under the
    // test. XSetWindowAttributes on LP64 is 112 bytes with `override_redirect` (an int) at byte 88.
    let change: unsafe extern "C" fn(*mut core::ffi::c_void, u64, u64, *const u64) -> i32 =
        x.sym(c"XChangeWindowAttributes");
    let mut attrs = [0u64; 14];
    attrs[11] = 1;
    // SAFETY: live display and window; `attrs` is a zeroed XSetWindowAttributes and only CWOverrideRedirect (1 << 9) is read.
    unsafe { change(x.dpy, win, 1 << 9, attrs.as_ptr()) };
    // StructureNotify: the server reports each applied resize with a ConfigureNotify.
    let select: unsafe extern "C" fn(*mut core::ffi::c_void, u64, i64) -> i32 =
        x.sym(c"XSelectInput");
    const STRUCTURE_NOTIFY_MASK: i64 = 1 << 17;
    // SAFETY: live display and window.
    unsafe { select(x.dpy, win, STRUCTURE_NOTIFY_MASK) };
    let map: unsafe extern "C" fn(*mut core::ffi::c_void, u64) -> i32 = x.sym(c"XMapWindow");
    // SAFETY: live display and window.
    unsafe { map(x.dpy, win) };
    x.sync();
    let attached = p.attach_surface(
        NativeSurface::Xlib {
            display: x.dpy as usize,
            window: win,
        },
        180,
        120,
    );
    let prims = [GpuPrimitive {
        rect_px: [10.0, 10.0, 80.0, 60.0],
        kind_flags_radius: 8 << 24,
        ..GpuPrimitive::default()
    }];
    let styles = [solid([3.0, 0.5, 0.2, 1.0])];
    if matches!(
        attached,
        Err(FfiError::Backend(
            "queue family cannot present to this surface"
        ))
    ) {
        let query: unsafe extern "C" fn(
            *mut core::ffi::c_void,
            *const core::ffi::c_char,
            *mut i32,
            *mut i32,
            *mut i32,
        ) -> i32 = x.sym(c"XQueryExtension");
        let (mut opcode, mut event, mut error) = (0, 0, 0);
        // SAFETY: the display is live and all three outputs are writable.
        let dri3 = unsafe { query(x.dpy, c"DRI3".as_ptr(), &mut opcode, &mut event, &mut error) };
        assert_eq!(dri3, 0, "presentation rejected on a DRI3 display");
        assert!(
            !gpu_required(),
            "required presentation unavailable on this display"
        );
        assert!(
            p.vulkan_device_mut()
                .expect("device")
                .swapchain_status()
                .is_none()
        );
        assert!(
            p.submit_quads(&prims, &styles, 180, 120)
                .hardware_dispatched,
            "rejected surface must leave offscreen Vulkan usable"
        );
        eprintln!("X11 without DRI3 verified rejection and offscreen recovery");
        x.close(win);
        return;
    }
    attached.expect("attach X11 surface");
    p.set_present_config(Some(PresentConfig {
        bloom_intensity: 0.6,
        ..PresentConfig::default()
    }));
    for _ in 0..6 {
        assert!(
            p.submit_quads(&prims, &styles, 180, 120)
                .hardware_dispatched
        );
    }
    // Allow any initial compositor/XWayland post-map configure to settle before baseline `s1`.
    std::thread::sleep(std::time::Duration::from_millis(25));
    for _ in 0..3 {
        assert!(
            p.submit_quads(&prims, &styles, 180, 120)
                .hardware_dispatched
        );
    }
    let s1 = p
        .vulkan_device_mut()
        .and_then(|d| d.swapchain_status())
        .expect("swapchain");
    eprintln!("X11 swapchain: {s1:?}");
    assert!(
        s1.presents >= 5 && s1.image_count >= 2 && s1.extent[0] > 0,
        "frames reach the presentation engine"
    );
    // A hidden window gets no image. Frames must stay short, say that they were not seen, and recover by themselves.
    let held = p
        .vulkan_device_mut()
        .expect("device")
        .hold_swapchain_images()
        .expect("hold images");
    let started = std::time::Instant::now();
    let mut unseen = 0;
    while {
        assert!(
            p.submit_quads(&prims, &styles, 180, 120)
                .hardware_dispatched
        );
        p.last_present_outcome() != morf_hal_native::PresentOutcome::Shown
    } {
        unseen += 1;
        assert!(unseen < 100, "never recovers");
    }
    eprintln!(
        "hidden window: {held} images held, {unseen} unseen frames in {:?}",
        started.elapsed()
    );
    assert!(held > 0 && unseen > 0, "the swapchain ran dry");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "a hidden window must not block the caller"
    );
    let s1 = p
        .vulkan_device_mut()
        .and_then(|d| d.swapchain_status())
        .expect("swapchain");
    // A new viewport on an unchanged window is a scaled present: the surface extent is the same, so no rebuild.
    let scaled = [
        s1.extent[0] + s1.extent[0] / 4,
        s1.extent[1] + s1.extent[1] / 4,
    ];
    for _ in 0..6 {
        assert!(
            p.submit_quads(&prims, &styles, scaled[0], scaled[1])
                .hardware_dispatched
        );
    }
    let s_scaled = p
        .vulkan_device_mut()
        .and_then(|d| d.swapchain_status())
        .expect("swapchain");
    eprintln!("scaled viewport {scaled:?}: {s_scaled:?}");
    assert!(
        s_scaled.rebuilds == s1.rebuilds
            && s_scaled.extent == s1.extent
            && s_scaled.presents > s1.presents,
        "a viewport change alone keeps the swapchain"
    );
    let new_size = [s1.extent[0] * 3 / 2, s1.extent[1] * 3 / 2];
    let resize: unsafe extern "C" fn(*mut core::ffi::c_void, u64, u32, u32) -> i32 =
        x.sym(c"XResizeWindow");
    // SAFETY: live display and window.
    unsafe { resize(x.dpy, win, new_size[0], new_size[1]) };
    // XSync only flushes the request; wait until the server reports the new size (a ConfigureNotify).
    let window_event: unsafe extern "C" fn(
        *mut core::ffi::c_void,
        u64,
        i64,
        *mut [u64; 24],
    ) -> i32 = x.sym(c"XWindowEvent");
    loop {
        let mut ev = [0u64; 24];
        // SAFETY: live display and window; `ev` is an XEvent (192 bytes on LP64). XConfigureEvent: `type` (int) at
        // byte 0, `width` and `height` (ints) at bytes 56 and 60.
        unsafe { window_event(x.dpy, win, STRUCTURE_NOTIFY_MASK, &mut ev) };
        const CONFIGURE_NOTIFY: u64 = 22;
        if ev[0] & 0xffff_ffff == CONFIGURE_NOTIFY
            && [ev[7] as u32, (ev[7] >> 32) as u32] == new_size
        {
            break;
        }
    }
    // Under XWayland, Mesa's WSI Present event queue can lag behind Xlib's ConfigureNotify; keep
    // submitting frames (yielding briefly once past the initial burst) until the swapchain rebuilds.
    let mut s2 = s_scaled;
    for attempt in 0..60 {
        assert!(
            p.submit_quads(&prims, &styles, new_size[0], new_size[1])
                .hardware_dispatched
        );
        s2 = p
            .vulkan_device_mut()
            .and_then(|d| d.swapchain_status())
            .expect("swapchain");
        if s2.rebuilds > s_scaled.rebuilds
            && s2.extent == new_size
            && s2.presents > s_scaled.presents
        {
            break;
        }
        if attempt >= 5 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    eprintln!("after resize: {s2:?}");
    assert!(
        s2.rebuilds > s_scaled.rebuilds && s2.extent == new_size && s2.presents > s_scaled.presents,
        "resize rebuilds the swapchain and keeps presenting"
    );
    p.detach_surface();
    assert!(
        p.vulkan_device_mut()
            .expect("device")
            .swapchain_status()
            .is_none()
    );
    assert!(
        p.submit_quads(&prims, &styles, new_size[0], new_size[1])
            .hardware_dispatched,
        "offscreen after detach"
    );
    x.close(win);
}

#[cfg(feature = "vulkan-ffi")]
#[test]
fn vulkan_fx_pool_trims_to_zero_immediately_without_waiting_120_frames() {
    // anti-slop:allow-silent-return live() asserts when MORF_REQUIRE_GPU=1 is set
    let Some(mut p) = live() else { return };
    let styles = [GpuStyle {
        fill_linear: [0.2, 0.6, 0.9, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let ops = [GpuEffectOp::Blur { sigma: 4.0 }];
    let splits = [
        Split::PushLayer { prim: 0, layer: 0 },
        Split::PopLayer { prim: 1, layer: 0 },
    ];

    let submit_blur = |p: &mut GpuPresenter, w: u32, h: u32| {
        let prims = [GpuPrimitive {
            rect_px: [0.0, 0.0, w as f32, h as f32],
            kind_flags_radius: PrimitiveKind::Quad as u32,
            style_id: 0,
            clip_id: 0,
            payload: 0.0,
        }];
        let layers = [GpuLayer {
            rect: [0, 0, w, h],
            opacity: 1.0,
            blend: morf_hal_native::BlendMode::SrcOver,
            tail_matrix_vec4: None,
            mask_vec4: None,
            effects_start: 0,
            effects_len: 1,
            clip: None,
        }];
        let fx = GpuFrameEffects {
            effect_shaders: &[],
            effect_ops: &ops,
            layers: &layers,
            layer_splits: &splits,
            backdrops: &[],
        };
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };
        let receipt = p
            .submit_frame_full(&frame, &[], &fx)
            .expect("submit FX blur layer");
        assert!(receipt.hardware_dispatched);
    };

    // Frame 1 populates frame slot 0's FX target pool.
    submit_blur(&mut p, 256, 256);
    let after_slot0 = p.fx_pool_resident_bytes();
    assert!(
        after_slot0 > 0,
        "frame 1 blur layer must allocate pooled FX targets in slot 0"
    );

    // Frame 2 populates frame slot 1's FX target pool so BOTH slots hold resident targets.
    submit_blur(&mut p, 256, 256);
    let after_both_slots = p.fx_pool_resident_bytes();
    assert!(
        after_both_slots > after_slot0,
        "frame 2 must populate the second FX pool slot (slot0={after_slot0}, both={after_both_slots})"
    );

    // Submit large distinct blur extents across BOTH frame slots so per-slot byte budgets
    // (16 MiB/slot, 32 MiB/device) evict LRU idle targets instead of growing unboundedly.
    for &(w, h) in &[
        (1024, 1024),
        (1024, 1024),
        (1280, 768),
        (1280, 768),
        (768, 1280),
        (768, 1280),
    ] {
        submit_blur(&mut p, w, h);
    }
    let budgeted = p.fx_pool_resident_bytes();
    assert!(
        budgeted > 0 && budgeted <= morf_hal_core::effects::DEFAULT_FX_POOL_BUDGET_BYTES,
        "resident FX pool bytes across both slots must stay within 32 MiB budget (got {budgeted} B)"
    );

    // Explicit trim drops BOTH frame slots to 0 B immediately without waiting 120 frames.
    p.trim_fx_pools();
    assert_eq!(
        p.fx_pool_resident_bytes(),
        0,
        "trim_fx_pools must drop all resident FX pool bytes across both slots to 0 immediately"
    );
}
