//! Images on real Vulkan hardware: RGBA8 pictures and R8/R16 value grids recoloured by a ramp, drawn natively from
//! the image texture (texels are uploaded, nothing is rasterized for the GPU). Oracle: the CPU compositor drawing the
//! same image from the same device-px inputs. Budget: half-float storage, plus for a ramp the premultiplied colour
//! change across one ramp texel (the GPU reads a 256-entry ramp, the CPU evaluates the stops). Partial uploads are counted in bytes:
//! a scrolling grid sends one column per frame, and only what changed since the texture last held the image.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use moose_morf::editor::GpuActiveBackend;
use moose_morf::images::IMAGE_TEXTURE_SIDE;
use moose_morf::{GpuSceneEncoder, MorfEditor, ParentWindow, PresentConfig};
use morf::geometry::vector::{ColorStop, Draw, Gradient};
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::host::View;
use morf::prelude::image;
use morf::{
    Fit, Image, ImageFilter, ImageFormat, ImageStyle, PaintCmd, Rect, ResolvedScene,
    SoftwareRenderer, Ui, ValueToneMap,
};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, FrameDamage, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

/// The largest premultiplied colour step between adjacent texels of a 256-texel ramp over `stops`:
/// |Δ(c·a)| ≤ |Δc|·a + c·|Δa|, with c and a in [0, 1].
fn ramp_texel(stops: &[ColorStop]) -> f32 {
    let at = |t: f32| {
        let c = Gradient::sample_stops(stops, t);
        let a = c[3].clamp(0.0, 1.0);
        [c[0] * a, c[1] * a, c[2] * a, a]
    };
    (0..255)
        .map(|k| {
            let (a, b) = (at(k as f32 / 255.0), at((k + 1) as f32 / 255.0));
            (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max)
}

fn stops() -> Vec<ColorStop> {
    vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.02, 0.0, 0.1, 1.0],
        },
        ColorStop {
            offset: 0.45,
            rgba: [0.9, 0.1, 0.3, 0.85],
        },
        ColorStop {
            offset: 1.0,
            rgba: [1.0, 0.95, 0.4, 1.0],
        },
    ]
}

/// A deterministic pseudo-random byte stream (no two neighbouring texels alike).
fn bytes(n: usize, seed: u32) -> Vec<u8> {
    (0..n as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8)
        .collect()
}

fn vulkan() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: image check skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    p.register_atlas(AtlasTextureDesc::images(
        AtlasTextureId::IMAGES,
        IMAGE_TEXTURE_SIDE,
    ))
    .expect("images");
    Some(p)
}

const S: f32 = 2.0;
const VP: [u32; 2] = [420, 300];

/// Encodes `cmds`, sends the frame with every staged upload and returns the GPU target plus the image bytes sent.
fn gpu_frame(
    p: &mut GpuPresenter,
    enc: &mut GpuSceneEncoder,
    cmds: &[PaintCmd],
) -> (Vec<[f32; 4]>, usize) {
    enc.encode(
        &ResolvedScene {
            groups: Vec::new(),
            keyed: Vec::new(),
            node_count: 1,
            commands: cmds.to_vec(),
        },
        S,
        VP,
        None,
    );
    assert!(enc.is_complete(), "the GPU draws images");
    assert!(
        enc.prims()
            .iter()
            .any(|q| q.kind() == Some(PrimitiveKind::Image)),
        "an image primitive"
    );
    let mut scratch = Vec::new();
    let mut ups: Vec<AtlasUploadDesc<'_>> = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let image_bytes: usize = enc
        .images()
        .uploads(AtlasTextureId::IMAGES)
        .map(|u| u.packed_len())
        .sum();
    ups.extend(enc.images().uploads(AtlasTextureId::IMAGES));
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: VP,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    drop(ups);
    enc.images_mut().sent();
    let got = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    (got, image_bytes)
}

/// The CPU compositor's picture of `cmds` (clip pushes and images) at the same device scale.
fn cpu_frame(cmds: &[PaintCmd]) -> LinearFramebuffer {
    cpu_frame_scaled(cmds, S, VP)
}

fn cpu_frame_scaled(cmds: &[PaintCmd], s: f32, vp: [u32; 2]) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(vp[0], vp[1]);
    for cmd in cmds {
        match cmd {
            PaintCmd::PushClip(r) => fb.set_clip_rect(Some(morf::geometry::Rect {
                x: r.x * s,
                y: r.y * s,
                w: r.w * s,
                h: r.h * s,
            })),
            PaintCmd::PopClip => fb.set_clip_rect(None),
            PaintCmd::Image { rect, image, style } => {
                let (t, ramp) = (image.texels(), image.ramp());
                let ([w, h], [ox, oy]) = (t.size(), t.origin());
                let ss = style.scaled(s);
                fb.composite_image_ex(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    [w, h],
                    &ss,
                    |i, j| t.linear_mapped((i + ox) % w, (j + oy) % h, ramp, ss.tone_map),
                );
            }
            PaintCmd::Draw(d) => {
                let scaled = d.transform(s, s, 0.0, 0.0);
                fb.composite_draw_list(std::slice::from_ref(&scaled), None);
            }
            _ => unreachable!(),
        }
    }
    fb
}

/// Worst per-channel difference, where, and how many oracle pixels are painted.
fn compare(name: &str, got: &[[f32; 4]], fb: &LinearFramebuffer, bound: f32) {
    let (mut worst, mut at, mut painted) = (0.0f32, (0, 0), 0usize);
    for (i, (g, c)) in got.iter().zip(&fb.pixels).enumerate() {
        painted += usize::from(c[3] > 0.0);
        let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
        if e > worst {
            (worst, at) = (e, (i as u32 % VP[0], i as u32 / VP[0]));
        }
    }
    eprintln!("{name}: {painted} px painted, worst |err| {worst:.5} at {at:?} (bound {bound:.5})");
    assert!(painted > 1000, "{name}: the oracle painted {painted} px");
    assert!(
        worst <= bound,
        "{name}: pixel {at:?} is off the CPU compositor by {worst} (bound {bound})"
    );
}

#[test]
fn vulkan_images_match_the_cpu_compositor() {
    let Some(mut p) = vulkan() else { return };
    let ramp = stops();
    let rgba = Image::from_rgba(7, 5, bytes(7 * 5 * 4, 11)).expect("rgba");
    let r16 = Image::blank(33, 17, ImageFormat::R16).with_ramp(ramp.clone());
    r16.write([0, 0, 33, 17], &bytes(33 * 17 * 2, 5));
    for k in 0..9 {
        r16.push_column(&bytes(17 * 2, 100 + k));
    }
    for k in 0..4 {
        r16.push_row(&bytes(33 * 2, 200 + k));
    }
    let r8 = Image::blank(16, 9, ImageFormat::R8);
    r8.write([0, 0, 16, 9], &bytes(16 * 9, 9));
    let fractional = Rect {
        x: 10.3,
        y: 7.6,
        w: 93.1,
        h: 61.7,
    };
    let plain = ImageStyle::default();
    let cases: Vec<(&str, Vec<PaintCmd>, f32)> = vec![
        (
            "rgba8, translucent, fractional edges",
            vec![PaintCmd::Image {
                rect: fractional,
                image: rgba.clone(),
                style: plain,
            }],
            0.0,
        ),
        (
            "rgba8, clipped",
            vec![
                PaintCmd::PushClip(Rect {
                    x: 30.0,
                    y: 20.0,
                    w: 50.0,
                    h: 40.0,
                }),
                PaintCmd::Image {
                    rect: fractional,
                    image: rgba,
                    style: plain,
                },
                PaintCmd::PopClip,
            ],
            0.0,
        ),
        (
            "r16 ring through a ramp",
            vec![PaintCmd::Image {
                rect: Rect {
                    x: 4.7,
                    y: 3.2,
                    w: 190.4,
                    h: 140.9,
                },
                image: r16,
                style: plain,
            }],
            ramp_texel(&ramp),
        ),
        (
            "r8, grey ramp",
            vec![PaintCmd::Image {
                rect: Rect {
                    x: 60.3,
                    y: 30.6,
                    w: 120.0,
                    h: 90.0,
                },
                image: r8.clone(),
                style: plain,
            }],
            ramp_texel(r8.ramp()),
        ),
    ];
    let mut enc = GpuSceneEncoder::new();
    for (name, cmds, texel) in cases {
        let (got, _) = gpu_frame(&mut p, &mut enc, &cmds);
        compare(name, &got, &cpu_frame(&cmds), texel + 2.0 / 1024.0);
    }
}

#[test]
fn rgba_texels_reach_the_screen_exactly() {
    // Whole texels at an integer scale: every interior pixel is its source byte decoded, independent of either renderer.
    let Some(mut p) = vulkan() else { return };
    let src = bytes(6 * 4 * 4, 3)
        .chunks(4)
        .map(|c| [c[0], c[1], c[2], 255])
        .collect::<Vec<_>>();
    let img = Image::from_rgba(6, 4, src.concat()).expect("rgba");
    let (got, _) = gpu_frame(
        &mut p,
        &mut GpuSceneEncoder::new(),
        &[PaintCmd::Image {
            rect: Rect {
                x: 8.0,
                y: 8.0,
                w: 60.0,
                h: 40.0,
            },
            image: img,
            style: ImageStyle::default(),
        }],
    );
    let dec = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    for (k, t) in src.iter().enumerate() {
        let (cx, cy) = (16 + (k % 6) as u32 * 20 + 10, 16 + (k / 6) as u32 * 20 + 10);
        let g = got[(cy * VP[0] + cx) as usize];
        for c in 0..3 {
            assert!(
                (g[c] - dec(t[c])).abs() <= 2.0 / 1024.0 * dec(t[c]).max(0.06),
                "texel {k} channel {c}: {} vs {}",
                g[c],
                dec(t[c])
            );
        }
        assert!((g[3] - 1.0).abs() < 1e-3);
    }
}

#[test]
fn a_scrolling_grid_uploads_only_what_changed() {
    let Some(mut p) = vulkan() else { return };
    let (w, h) = (64u32, 40u32);
    let grid = Image::blank(w, h, ImageFormat::R16).with_ramp(stops());
    grid.write([0, 0, w, h], &bytes((w * h * 2) as usize, 1));
    let cmds = [PaintCmd::Image {
        rect: Rect {
            x: 5.0,
            y: 5.0,
            w: 192.0,
            h: 120.0,
        },
        image: grid.clone(),
        style: ImageStyle::default(),
    }];
    let bound = ramp_texel(&stops()) + 2.0 / 1024.0;
    let mut enc = GpuSceneEncoder::new();
    let (_, first) = gpu_frame(&mut p, &mut enc, &cmds);
    assert_eq!(first, (w * h * 4) as usize, "a new image is sent whole");
    let (_, idle) = gpu_frame(&mut p, &mut enc, &cmds);
    assert_eq!(idle, 0, "an unchanged image sends nothing");
    // One column a frame: one column of texels each frame, and the picture scrolls.
    for k in 0..5 {
        grid.push_column(&bytes((h * 2) as usize, 50 + k));
        let (got, sent) = gpu_frame(&mut p, &mut enc, &cmds);
        assert_eq!(
            sent,
            (h * 4) as usize,
            "frame {k}: one column of {h} texels"
        );
        compare(&format!("column {k}"), &got, &cpu_frame(&cmds), bound);
    }
    // Frames the GPU did not carry (a CPU present) keep their columns staged; the next GPU frame sends them all.
    for k in 0..3 {
        grid.push_column(&bytes((h * 2) as usize, 70 + k));
        enc.encode(
            &ResolvedScene {
                groups: Vec::new(),
                keyed: Vec::new(),
                node_count: 1,
                commands: cmds.to_vec(),
            },
            S,
            VP,
            None,
        );
    }
    assert_eq!(
        enc.images().pending_bytes(),
        (3 * h * 4) as usize,
        "three skipped columns stay staged"
    );
    let (got, sent) = gpu_frame(&mut p, &mut enc, &cmds);
    assert_eq!(sent, (3 * h * 4) as usize);
    compare("after skipped frames", &got, &cpu_frame(&cmds), bound);
    // A reader further behind than the write log gets the whole image again.
    for k in 0..100 {
        grid.push_column(&bytes((h * 2) as usize, 300 + k));
    }
    let (got, sent) = gpu_frame(&mut p, &mut enc, &cmds);
    assert_eq!(
        sent,
        (w * h * 4) as usize,
        "past the log the image is sent whole"
    );
    compare("after a long gap", &got, &cpu_frame(&cmds), bound);
}

struct Spectro {
    grid: Image,
    changed: Arc<AtomicBool>,
}
impl View for Spectro {
    fn changed(&mut self) -> bool {
        self.changed.swap(false, Relaxed)
    }
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        image(self.grid.clone()).size(192.0, 120.0)
    }
}

#[test]
fn an_editor_idles_at_0_hz_and_wakes_for_one_column() {
    let (w, h) = (64u32, 40u32);
    let grid = Image::blank(w, h, ImageFormat::R8).with_ramp(stops());
    let changed = Arc::new(AtomicBool::new(false));
    let mut ed = Box::new(
        MorfEditor::open(
            ParentWindow::Headless,
            200,
            130,
            1.0,
            "GpuImages",
            Spectro {
                grid: grid.clone(),
                changed: changed.clone(),
            },
        )
        .expect("open"),
    );
    ed.set_present_config(Some(PresentConfig::default()));
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: editor image check skipped");
        return;
    }
    assert!(ed.tick(1.0 / 60.0).expect("first frame"));
    let first = ed.last_gpu_receipt().expect("first GPU frame");
    assert!(
        first.hardware_dispatched && first.atlas_bytes >= (w * h * 4) as usize,
        "{first:?}"
    );
    for _ in 0..3 {
        assert!(
            !ed.tick(1.0 / 60.0).expect("idle tick"),
            "an unchanged image idles at 0 Hz"
        );
    }
    for k in 0..3 {
        grid.push_column(&bytes(h as usize, k));
        changed.store(true, Relaxed);
        assert!(
            ed.tick(1.0 / 60.0).expect("column tick"),
            "a new column draws a frame"
        );
        let r = ed.last_gpu_receipt().expect("column frame");
        assert!(
            r.hardware_dispatched && ed.gpu_encoder().is_complete(),
            "{r:?}"
        );
        assert_eq!(
            r.atlas_bytes,
            (h * 4) as usize,
            "column {k}: only the new column is uploaded"
        );
        assert!(
            !ed.tick(1.0 / 60.0).expect("idle tick"),
            "back to 0 Hz after the column"
        );
    }
}

/// Minimal Xlib through dlopen (no link-time X11 dependency): a mapped, override-redirect parent window.
#[allow(unsafe_code)] // test-only Xlib FFI, as morf-hal-native gpu_effects
fn x11_parent(w: u32, h: u32) -> Option<u64> {
    unsafe extern "C" {
        fn dlopen(f: *const core::ffi::c_char, flags: i32) -> *mut core::ffi::c_void;
        fn dlsym(h: *mut core::ffi::c_void, s: *const core::ffi::c_char) -> *mut core::ffi::c_void;
    }
    std::env::var_os("DISPLAY")?;
    // SAFETY: test-only dlopen of the system Xlib; each symbol is cast to its documented signature.
    unsafe {
        let lib = dlopen(c"libX11.so.6".as_ptr(), 2);
        if lib.is_null() {
            return None;
        }
        let sym = |n: &core::ffi::CStr| {
            let s = dlsym(lib, n.as_ptr());
            assert!(!s.is_null(), "{n:?}");
            s
        };
        let open: unsafe extern "C" fn(*const core::ffi::c_char) -> *mut core::ffi::c_void =
            core::mem::transmute(sym(c"XOpenDisplay"));
        let dpy = open(core::ptr::null());
        if dpy.is_null() {
            return None;
        }
        let root: unsafe extern "C" fn(*mut core::ffi::c_void) -> u64 =
            core::mem::transmute(sym(c"XDefaultRootWindow"));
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
        ) -> u64 = core::mem::transmute(sym(c"XCreateSimpleWindow"));
        let change: unsafe extern "C" fn(*mut core::ffi::c_void, u64, u64, *const u64) -> i32 =
            core::mem::transmute(sym(c"XChangeWindowAttributes"));
        let map: unsafe extern "C" fn(*mut core::ffi::c_void, u64) -> i32 =
            core::mem::transmute(sym(c"XMapWindow"));
        let sync: unsafe extern "C" fn(*mut core::ffi::c_void, i32) -> i32 =
            core::mem::transmute(sym(c"XSync"));
        let win = create(dpy, root(dpy), 0, 0, w, h, 0, 0, 0);
        // Override-redirect (CWOverrideRedirect, byte 88 of XSetWindowAttributes): a tiling WM must not resize it.
        let mut attrs = [0u64; 14];
        attrs[11] = 1;
        change(dpy, win, 1 << 9, attrs.as_ptr());
        map(dpy, win);
        sync(dpy, 0);
        Some(win)
    }
}

/// Real-window probe: a 512 x 256 R16 spectrogram scrolling one column a frame inside a real X11 window, at 1x and
/// 2x. Every changed frame is GPU-presented (no CPU fallback) and stays under 16 ms; each frame uploads one column.
/// `MORF_REQUIRE_GPU=1 build-slot cargo test --profile perf -p moose-morf --features vulkan-ffi --test gpu_images -- --ignored --nocapture`
#[test]
#[ignore = "needs an X display and a Vulkan GPU; run by hand"]
fn spectrogram_in_a_real_window() {
    let (gw, gh) = (512u32, 256u32);
    for scale in [1.0f64, 2.0] {
        let (lw, lh) = (560u32, 300u32);
        // silent-skip-ok: no X display; the offscreen suites above still cover the GPU path.
        let Some(xid) = x11_parent(
            (f64::from(lw) * scale) as u32,
            (f64::from(lh) * scale) as u32,
        ) else {
            eprintln!("no X display: probe skipped");
            return;
        };
        let grid = Image::blank(gw, gh, ImageFormat::R16).with_ramp(stops());
        let changed = Arc::new(AtomicBool::new(false));
        struct Wide(Spectro);
        impl View for Wide {
            fn changed(&mut self) -> bool {
                self.0.changed()
            }
            fn build(&mut self, _ui: &mut Ui) -> morf::El {
                image(self.0.grid.clone()).size(540.0, 280.0)
            }
        }
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::X11(xid as u32),
                lw,
                lh,
                scale,
                "Spectro",
                Wide(Spectro {
                    grid: grid.clone(),
                    changed: changed.clone(),
                }),
            )
            .expect("open"),
        );
        assert!(
            ed.gpu_surface_attached() && ed.gpu_backend() == GpuActiveBackend::Vulkan,
            "scale {scale}: a Vulkan swapchain on the real window"
        );
        ed.tick(1.0 / 60.0).expect("first frame");
        let (mut times, mut gpu_frames, mut col) = (Vec::new(), 0u32, vec![0u8; (gh * 2) as usize]);
        for f in 0..240u32 {
            for (y, c) in col.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                c.copy_from_slice(&((((f * 7 + y as u32 * 13) % 997) * 65) as u16).to_le_bytes());
            }
            grid.push_column(&col);
            changed.store(true, Relaxed);
            let t0 = std::time::Instant::now();
            assert!(ed.tick(1.0 / 60.0).expect("tick"), "frame {f} draws");
            times.push(t0.elapsed().as_secs_f64() * 1e3);
            let r = ed.last_gpu_receipt().expect("receipt");
            if r.hardware_dispatched && r.frame_index > 0 {
                gpu_frames += 1;
            }
            assert_eq!(
                r.atlas_bytes,
                (gh * 4) as usize,
                "frame {f}: one column uploaded"
            );
        }
        times.sort_by(f64::total_cmp);
        let (med, p99, max) = (
            times[times.len() / 2],
            times[times.len() * 99 / 100],
            times[times.len() - 1],
        );
        eprintln!(
            "scale {scale}: {gpu_frames}/240 GPU-presented, ms/frame median {med:.3} p99 {p99:.3} max {max:.3}, fallbacks {:?}",
            ed.fallback_counts()
        );
        assert_eq!(
            ed.fallback_counts().total(),
            0,
            "scale {scale}: no CPU fallback"
        );
        assert!(
            gpu_frames == 240 && p99 < 16.0,
            "scale {scale}: every frame on the GPU under 16 ms (p99 {p99:.2} ms)"
        );
    }
}

#[test]
fn vulkan_image_modes_and_draw_image_match_cpu() {
    let Some(mut p) = vulkan() else { return };
    // High-contrast 16x8 sprite (distinct corners, edges, and center for 9-slice / Fit / bilinear verification).
    let mut sprite_px = vec![0u8; 16 * 8 * 4];
    for y in 0..8usize {
        for x in 0..16usize {
            let i = (y * 16 + x) * 4;
            let (x_out, y_out) = (!(3..13).contains(&x), !(2..6).contains(&y));
            let corner = x_out && y_out;
            let edge = !corner && (x_out || y_out);
            sprite_px[i..i + 4].copy_from_slice(&if corner {
                [240, 60, 40, 255]
            } else if edge {
                [40, 220, 90, 220]
            } else {
                [(x as u8) * 16, (y as u8) * 32, 230, 190]
            });
        }
    }
    let sprite = Image::from_rgba(16, 8, sprite_px).expect("sprite");
    let dst = Rect {
        x: 14.0,
        y: 12.0,
        w: 140.0,
        h: 96.0,
    };
    let tint = [0.85, 0.55, 0.95, 0.75];
    let radii = [16.0, 28.0, 8.0, 20.0];
    let cases: Vec<(&str, PaintCmd)> = vec![
        (
            "bilinear + tint",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default()
                    .with_filter(ImageFilter::Linear)
                    .with_tint(tint),
            },
        ),
        (
            "fit contain + linear",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default()
                    .with_fit(Fit::Contain)
                    .with_filter(ImageFilter::Linear),
            },
        ),
        (
            "fit cover + rounded crop",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default()
                    .with_fit(Fit::Cover)
                    .with_filter(ImageFilter::Linear)
                    .with_radii(radii),
            },
        ),
        (
            "fit none + rounded crop",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default()
                    .with_fit(Fit::None)
                    .with_tint(tint)
                    .with_radii([4.0; 4]),
            },
        ),
        (
            "9-slice nearest",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default().with_nine_slice([2.0, 3.0, 2.0, 3.0]),
            },
        ),
        (
            "9-slice linear + tint + rounded",
            PaintCmd::Image {
                rect: dst,
                image: sprite.clone(),
                style: ImageStyle::default()
                    .with_nine_slice([2.0, 3.0, 2.0, 3.0])
                    .with_filter(ImageFilter::Linear)
                    .with_tint(tint)
                    .with_radii(radii),
            },
        ),
        (
            "9-slice squashed box",
            PaintCmd::Image {
                rect: Rect {
                    x: 20.0,
                    y: 20.0,
                    w: 4.0,
                    h: 3.0,
                },
                image: sprite.clone(),
                style: ImageStyle::default().with_nine_slice([2.0, 3.0, 2.0, 3.0]),
            },
        ),
        (
            "Draw::Image plain",
            PaintCmd::Draw(Draw::image(18.0, 16.0, 128.0, 64.0, sprite.clone())),
        ),
        (
            "Draw::Image styled",
            PaintCmd::Draw(Draw::image_styled(
                morf::geometry::Rect {
                    x: 18.0,
                    y: 16.0,
                    w: 120.0,
                    h: 72.0,
                },
                sprite.clone(),
                ImageStyle::default()
                    .with_fit(Fit::Cover)
                    .with_filter(ImageFilter::Linear)
                    .with_tint(tint)
                    .with_radii(radii),
            )),
        ),
    ];
    for s in [1.0f32, 2.0f32] {
        let vp = [(200.0 * s) as u32, (140.0 * s) as u32];
        let mut enc = GpuSceneEncoder::new();
        for (name, cmd) in &cases {
            let scene = ResolvedScene {
                groups: Vec::new(),
                keyed: Vec::new(),
                node_count: 1,
                commands: vec![cmd.clone()],
            };
            enc.encode(&scene, s, vp, None);
            assert!(enc.is_complete(), "{name} ({s}x): GPU draws it");
            assert!(
                enc.prims()
                    .iter()
                    .any(|q| q.kind() == Some(PrimitiveKind::Image)),
                "{name} ({s}x): emits Image prim"
            );
            let mut scratch = Vec::new();
            let mut ups: Vec<AtlasUploadDesc<'_>> = ramp_atlas_uploads(
                enc.ramp_atlas_mut(),
                AtlasTextureId::COLOR_RAMP,
                &mut scratch,
            );
            ups.extend(enc.images().uploads(AtlasTextureId::IMAGES));
            let frame = GpuFrame {
                damage: FrameDamage::Full,
                prims: enc.prims(),
                styles: enc.styles(),
                atlas_uploads: &ups,
                viewport: vp,
                clear_color: Some([0.0; 4]),
                shaders: &[],
            };
            assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
            drop(ups);
            enc.images_mut().sent();
            let got = p
                .vulkan_device_mut()
                .expect("vk")
                .read_target_linear()
                .expect("readback");
            let fb = cpu_frame_scaled(std::slice::from_ref(cmd), s, vp);
            let (mut worst, mut at, mut painted) = (0.0f32, (0, 0), 0usize);
            for (i, (g, c)) in got.iter().zip(&fb.pixels).enumerate() {
                painted += usize::from(c[3] > 0.0);
                let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
                if e > worst {
                    (worst, at) = (e, (i as u32 % vp[0], i as u32 / vp[0]));
                }
            }
            eprintln!("{name} ({s}x): {painted} px, worst |err| {worst:.5} at {at:?}");
            assert!(painted > 0, "{name} ({s}x): painted nothing");
            assert!(
                worst <= 2.0 / 1024.0,
                "{name} ({s}x): pixel {at:?} off by {worst}"
            );
        }
    }
    // Independent semantic checks: Contain letterboxes vertically (top/bottom empty), rounded crop cuts corner, 9-slice preserves corner texel.
    let contain_fb = cpu_frame_scaled(
        &[PaintCmd::Image {
            rect: dst,
            image: sprite.clone(),
            style: ImageStyle::default().with_fit(Fit::Contain),
        }],
        1.0,
        [200, 140],
    );
    assert!(
        contain_fb.pixel(84, 15)[3] < 0.01 && contain_fb.pixel(84, 60)[3] > 0.5,
        "Fit::Contain letterboxes 2:1 image inside 140x96 box"
    );
    let round_fb = cpu_frame_scaled(
        &[PaintCmd::Image {
            rect: dst,
            image: sprite.clone(),
            style: ImageStyle::default().with_radii([24.0; 4]),
        }],
        1.0,
        [200, 140],
    );
    assert!(
        round_fb.pixel(15, 13)[3] < 0.01 && round_fb.pixel(84, 60)[3] > 0.5,
        "rounded crop clips corners"
    );
    let slice_fb = cpu_frame_scaled(
        &[PaintCmd::Image {
            rect: dst,
            image: sprite,
            style: ImageStyle::default().with_nine_slice([2.0, 3.0, 2.0, 3.0]),
        }],
        1.0,
        [200, 140],
    );
    assert!(
        slice_fb.pixel(15, 13)[0] > 0.7 && slice_fb.pixel(15, 13)[1] < 0.1,
        "9-slice keeps top-left corner texel"
    );
    assert!(
        slice_fb.pixel(84, 60)[2] > 0.5 && slice_fb.pixel(84, 60)[0] < 0.3,
        "9-slice stretches blue center"
    );
}

#[test]
fn vulkan_value_tonemap_matches_cpu_compositor_and_dirties_only_image_tile() {
    let Some(mut p) = vulkan() else { return };
    let ramp = stops();
    let r16 = Image::blank(64, 16, ImageFormat::R16).with_ramp(ramp.clone());
    let mut raw = Vec::with_capacity(64 * 16 * 2);
    for y in 0..16u32 {
        for x in 0..64u32 {
            let q = (x * 1024 + y * 16).min(65535) as u16;
            raw.extend_from_slice(&q.to_le_bytes());
        }
    }
    r16.write([0, 0, 64, 16], &raw);

    let tm_high = ValueToneMap::for_raw_db(-96.0, -72.0, 84.0, 1.35);
    let tm_std = ValueToneMap::for_raw_db(-84.0, 0.0, 84.0, 1.35);
    let cmds = vec![
        PaintCmd::Image {
            rect: Rect {
                x: 8.0,
                y: 8.0,
                w: 128.0,
                h: 48.0,
            },
            image: r16.clone(),
            style: ImageStyle::default()
                .with_filter(ImageFilter::Linear)
                .with_tone_map(Some(tm_high)),
        },
        PaintCmd::Image {
            rect: Rect {
                x: 8.0,
                y: 72.0,
                w: 128.0,
                h: 48.0,
            },
            image: r16.clone(),
            style: ImageStyle::default()
                .with_filter(ImageFilter::Linear)
                .with_radii([8.0; 4])
                .with_tone_map(Some(tm_std)),
        },
        PaintCmd::Draw(Draw::image_styled(
            morf::geometry::Rect {
                x: 142.0,
                y: 8.0,
                w: 64.0,
                h: 112.0,
            },
            r16.clone(),
            ImageStyle::default()
                .with_filter(ImageFilter::Nearest)
                .with_tone_map(Some(tm_high)),
        )),
    ];

    let mut enc = GpuSceneEncoder::new();
    let (got, _) = gpu_frame(&mut p, &mut enc, &cmds);
    let fb = cpu_frame(&cmds);
    compare(
        "value_tonemap (plain + ext + Draw::Image)",
        &got,
        &fb,
        ramp_texel(&ramp) + 4.0 / 1024.0,
    );

    // Verify SoftwareRenderer tile damage hashes `style.tone_map` so changing Floor/Brightness dirties ONLY the image tile.
    let mut renderer = SoftwareRenderer::new(420, 300);
    let static_quad = PaintCmd::Quad {
        rect: Rect {
            x: 300.0,
            y: 200.0,
            w: 80.0,
            h: 60.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(morf::geometry::vector::Paint::Solid([0.2, 0.4, 0.8, 1.0])),
        stroke: None,
    };
    let s1 = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 2,
        commands: vec![
            static_quad.clone(),
            PaintCmd::Image {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 60.0,
                    h: 40.0,
                },
                image: r16.clone(),
                style: ImageStyle::default().with_tone_map(Some(tm_std)),
            },
        ],
    };
    let s2 = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 2,
        commands: vec![
            static_quad,
            PaintCmd::Image {
                rect: Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 60.0,
                    h: 40.0,
                },
                image: r16,
                style: ImageStyle::default().with_tone_map(Some(tm_high)),
            },
        ],
    };
    renderer.prepare_scaled(&s1, 1.0, 420, 300);
    renderer.prepare_scaled(&s2, 1.0, 420, 300);
    let dmg = renderer.last_damage_rects();
    assert!(!dmg.is_empty(), "changing tone_map must produce damage");
    assert!(
        dmg.iter().all(|r| r.x + r.w <= 150.0 && r.y + r.h <= 150.0),
        "changing tone_map must dirty ONLY the image tile, got {dmg:?}"
    );
}

#[test]
fn vulkan_oversized_tiled_images_match_the_cpu_compositor() {
    let Some(mut p) = vulkan() else { return };
    // Tall (> IMAGE_TEXTURE_SIDE) filmstrip-shaped image and wide banner, tested with Nearest, Linear, and rounded corners.
    let (tw, th) = (47u32, IMAGE_TEXTURE_SIDE + 509);
    let mut tall_px = vec![0u8; (tw as usize) * (th as usize) * 4];
    for y in 0..th {
        for x in 0..tw {
            let i = ((y * tw + x) * 4) as usize;
            tall_px[i] = ((x * 5 + y) & 0xff) as u8;
            tall_px[i + 1] = ((y * 255) / th) as u8;
            tall_px[i + 2] = (255 - ((x * 255) / tw)) as u8;
            tall_px[i + 3] = 255;
        }
    }
    let tall = Image::from_rgba(tw, th, tall_px).expect("tall");

    let (ww, wh) = (IMAGE_TEXTURE_SIDE + 512, 48u32);
    let mut wide_px = vec![0u8; (ww as usize) * (wh as usize) * 4];
    for y in 0..wh {
        for x in 0..ww {
            let i = ((y * ww + x) * 4) as usize;
            wide_px[i] = ((x * 255) / ww) as u8;
            wide_px[i + 1] = ((y * 5 + x) & 0xff) as u8;
            wide_px[i + 2] = 180;
            wide_px[i + 3] = 230;
        }
    }
    let wide = Image::from_rgba(ww, wh, wide_px).expect("wide");

    let cases: [(&str, PaintCmd); 4] = [
        (
            "tall nearest",
            PaintCmd::Image {
                rect: Rect {
                    x: 10.0,
                    y: 8.0,
                    w: 60.0,
                    h: 130.0,
                },
                image: tall.clone(),
                style: ImageStyle::default(),
            },
        ),
        (
            "tall linear",
            PaintCmd::Image {
                rect: Rect {
                    x: 10.3,
                    y: 8.4,
                    w: 60.0,
                    h: 130.0,
                },
                image: tall,
                style: ImageStyle::default().with_filter(ImageFilter::Linear),
            },
        ),
        (
            "wide linear",
            PaintCmd::Image {
                rect: Rect {
                    x: 12.0,
                    y: 20.0,
                    w: 180.0,
                    h: 48.0,
                },
                image: wide.clone(),
                style: ImageStyle::default().with_filter(ImageFilter::Linear),
            },
        ),
        (
            "wide linear + rounded",
            PaintCmd::Image {
                rect: Rect {
                    x: 12.0,
                    y: 20.0,
                    w: 180.0,
                    h: 48.0,
                },
                image: wide,
                style: ImageStyle::default()
                    .with_filter(ImageFilter::Linear)
                    .with_radii([12.0; 4]),
            },
        ),
    ];
    let mut enc = GpuSceneEncoder::new();
    for (name, cmd) in cases {
        let (got, _) = gpu_frame(&mut p, &mut enc, std::slice::from_ref(&cmd));
        compare(
            name,
            &got,
            &cpu_frame(std::slice::from_ref(&cmd)),
            2.0 / 1024.0,
        );
    }
}

#[test]
fn vulkan_dynamic_staging_grows_above_20_mib_for_4096_atlas() {
    let Some(mut p) = vulkan() else { return };
    // 3072×2048 RGBA8 = 24 MiB single-frame atlas upload (> old 20 MiB static staging cap, fits in 4096×4096 atlas).
    let (w, h) = (3072u32, 2048u32);
    let mut px = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        let g = ((y * 255) / h) as u8;
        let row = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            let i = row + (x as usize) * 4;
            px[i] = ((x * 255) / w) as u8;
            px[i + 1] = g;
            px[i + 2] = 160;
            px[i + 3] = 255;
        }
    }
    let big = Image::from_rgba(w, h, px).expect("24 MiB image");
    let cmd = PaintCmd::Image {
        rect: Rect {
            x: 8.0,
            y: 8.0,
            w: 180.0,
            h: 120.0,
        },
        image: big,
        style: ImageStyle::default().with_filter(ImageFilter::Linear),
    };
    let mut enc = GpuSceneEncoder::new();
    let (got, _) = gpu_frame(&mut p, &mut enc, std::slice::from_ref(&cmd));
    assert!(
        enc.is_complete(),
        "3072×2048 image must fit directly in 4096×4096 atlas"
    );
    compare(
        "24 MiB dynamic staging",
        &got,
        &cpu_frame(std::slice::from_ref(&cmd)),
        2.0 / 1024.0,
    );
}
