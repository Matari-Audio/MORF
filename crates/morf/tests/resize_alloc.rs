//! Independent twin & allocation oracle for zero-alloc pure resizes, `ColorStops`, `PAINT_POOL`,
//! `Font::clone()` (`Arc<str>`), `TextStr` / `text_str` / `text_fmt`, and `ColorRampAtlas::bake_ramp`.

use morf::raw::Focus as _;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use morf::geometry::Point;
use morf::geometry::vector::{Cap, ColorStop, Draw, Gradient, Paint, Path, StrokeStyle};
use morf::gpu::{ColorRampAtlas, ColorStop as GpuStop};
use morf::prelude::*;
use morf::raw::*;
use morf::theme::LinearRgba;

struct Counter;
static TRACK: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: Counter = Counter;

// Safety: delegates directly to `System` allocator and increments an atomic counter when enabled.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK.load(Relaxed) != 0 {
            COUNT.fetch_add(1, Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if TRACK.load(Relaxed) != 0 {
            COUNT.fetch_add(1, Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn measure_allocs<R>(f: impl FnOnce() -> R) -> (usize, R) {
    COUNT.store(0, Relaxed);
    TRACK.store(1, Relaxed);
    let r = f();
    TRACK.store(0, Relaxed);
    (COUNT.load(Relaxed), r)
}

#[derive(Clone)]
struct BenchView {
    v: f32,
    changed: bool,
    read_rect: bool,
    font: Font,
    builds: usize,
    zoom: f64,
}

impl View for BenchView {
    fn changed(&mut self) -> bool {
        std::mem::replace(&mut self.changed, false)
    }
    fn user_scale_override(&self) -> Option<f32> {
        Some(self.zoom as f32)
    }
    fn build(&mut self, ui: &mut Ui) -> El {
        self.builds += 1;
        let extra_w = if self.read_rect {
            ui.rect("card0")
                .map_or(0.0, |r| if r.w > 500.0 { 12.0 } else { 0.0 })
        } else {
            0.0
        };
        let v = self.v;
        let f = &self.font;
        let knobs = row((0..16).map(move |c| {
            let kv = if c == 0 { v } else { 0.25 + c as f32 * 0.03 };
            canvas_sized(move |b| {
                let mut arc = Path::new();
                arc.arc(
                    Point {
                        x: b.x + b.w * 0.5,
                        y: b.y + b.h * 0.5,
                    },
                    b.h * 0.4,
                    -2.35,
                    4.7 * kv,
                );
                vec![Draw::stroke(
                    arc,
                    Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                    StrokeStyle {
                        width: 1.5,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                )]
            })
            .size(12.0, 10.0)
        }))
        .gap(2.0)
        .pad(2.0)
        .fill(Color::oklch(0.2, 0.01, 260.0))
        .radius(3.0);

        let grad = Gradient::linear(
            Point { x: 0.0, y: 0.0 },
            Point { x: 0.0, y: 40.0 },
            [
                ColorStop {
                    offset: 0.0,
                    rgba: [0.8, 0.3 + v * 0.2, 0.2, 1.0],
                },
                ColorStop {
                    offset: 1.0,
                    rgba: [0.1, 0.2, 0.5, 1.0],
                },
            ],
        );
        let card = block(Len::Fill, 40.0 + extra_w)
            .id("card0")
            .radius(8.0)
            .shadow(0.0, 4.0, 8.0, 0.0, Color::oklcha(0.0, 0.0, 0.0, 0.5))
            .fill_gradient(grad);

        let memo_row = ui.memo(7, CanvasKey::new(7).f32(v).finish(), |_| {
            let lbl = text_str("GAIN")
                .font(f.clone())
                .text_size(11.0)
                .fill(Color::oklch(0.9, 0.01, 260.0));
            let val = text_fmt(format_args!("{:.2} dB", v * 24.0 - 12.0))
                .font(f.clone())
                .text_size(11.0)
                .fill(Color::oklch(0.9, 0.01, 260.0));
            row([lbl, val]).gap(6.0).pad(4.0)
        });

        let btn = block(80.0, 24.0)
            .id("btn")
            .focusable()
            .fill(if ui.hovered("btn") {
                Color::oklch(0.7, 0.15, 140.0)
            } else {
                Color::oklch(0.3, 0.02, 260.0)
            });

        col([knobs, card, memo_row, btn])
            .gap(4.0)
            .pad(6.0)
            .fill(Color::oklch(0.12, 0.01, 260.0))
    }
}

fn render_driver(d: &Driver<BenchView>, w: u32, h: u32, scale: f32) -> (Pixmap, usize) {
    let mut r = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);
    r.render_scene_scaled(d.ui().scene(), scale, &mut px);
    (px, d.ui().scene().node_count)
}

#[test]
fn pure_resize_and_alloc_free_paths_match_uncached_twin() {
    let font = Font::new("BenchSans", 12.0, 400);
    let v0 = BenchView {
        v: 0.4,
        changed: true,
        read_rect: false,
        font: font.clone(),
        builds: 0,
        zoom: 1.0,
    };

    // 1. Twin equivalence across 35 steps: pure resizes, value changes, scale changes, zoom changes, hover.
    let mut fast = Driver::new(
        v0.clone(),
        Ui::new(Look::StudioDark),
        Size::new(400.0, 260.0),
        1.0,
    );
    let mut ref_drv = Driver::new(
        v0.clone(),
        Ui::new(Look::StudioDark),
        Size::new(400.0, 260.0),
        1.0,
    );
    fast.advance(0.016);
    ref_drv.advance(0.016);

    let sizes = [(480u32, 300u32), (400, 260), (520, 320), (360, 240)];
    let mut rng = 0x5eed_cafe_u64;
    let mut next = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        rng
    };

    let mut pure_resize_steps = 0usize;
    let builds_before = fast.view().builds;
    let (mut w, mut h, mut sc) = (400u32, 260u32, 1.0f64);

    for step in 0..35 {
        let mode = (next() >> 32) % 5;
        match mode {
            0 | 1 => {
                // Pure (w, h) resize: fast must skip View::build and match ref bit-for-bit.
                let (nw, nh) = sizes[(step as usize) % sizes.len()];
                (w, h) = (nw, nh);
                fast.resize(w as f32, h as f32, sc);
                ref_drv.resize(w as f32, h as f32, sc);
                ref_drv.mark_dirty(); // force fresh rebuild in reference twin
                let b0 = fast.view().builds;
                assert!(fast.advance(0.016).is_some());
                assert!(ref_drv.advance(0.016).is_some());
                assert_eq!(
                    fast.view().builds,
                    b0,
                    "step {step}: pure resize must skip View::build"
                );
                pure_resize_steps += 1;
            }
            2 => {
                // Value change
                let nv = ((next() >> 40) as f32) / ((1u32 << 24) as f32);
                (fast.view_mut().v, fast.view_mut().changed) = (nv, true);
                (ref_drv.view_mut().v, ref_drv.view_mut().changed) = (nv, true);
                assert!(fast.advance(0.016).is_some());
                assert!(ref_drv.advance(0.016).is_some());
            }
            3 => {
                // Scale change -> must rebuild
                sc = if (sc - 1.0).abs() < 1e-6 { 2.0 } else { 1.0 };
                let b0 = fast.view().builds;
                fast.resize(w as f32, h as f32, sc);
                ref_drv.resize(w as f32, h as f32, sc);
                assert!(fast.advance(0.016).is_some());
                assert!(ref_drv.advance(0.016).is_some());
                assert_eq!(
                    fast.view().builds,
                    b0 + 1,
                    "step {step}: scale change must rebuild"
                );
            }
            _ => {
                // Zoom change -> must rebuild
                let z = if (fast.view().zoom - 1.0).abs() < 1e-6 {
                    1.25
                } else {
                    1.0
                };
                fast.view_mut().zoom = z;
                ref_drv.view_mut().zoom = z;
                let b0 = fast.view().builds;
                assert!(fast.advance(0.016).is_some());
                assert!(ref_drv.advance(0.016).is_some());
                assert_eq!(
                    fast.view().builds,
                    b0 + 1,
                    "step {step}: zoom change must rebuild"
                );
            }
        }
        let (pw, ph) = (
            (w as f64 * sc).round() as u32,
            (h as f64 * sc).round() as u32,
        );
        let (px_fast, nc_fast) = render_driver(&fast, pw, ph, (sc * fast.zoom()) as f32);
        let (px_ref, nc_ref) = render_driver(&ref_drv, pw, ph, (sc * ref_drv.zoom()) as f32);
        assert_eq!(nc_fast, nc_ref, "step {step}: node_count mismatch");
        assert_eq!(
            px_fast, px_ref,
            "step {step}: pixel mismatch vs uncached twin"
        );
    }
    assert!(
        pure_resize_steps >= 8 && fast.view().builds < ref_drv.view().builds && builds_before >= 1
    );

    // 2. A view that reads ui.rect() during build MUST rebuild on pure resize.
    let v_read = BenchView {
        v: 0.4,
        changed: true,
        read_rect: true,
        font: font.clone(),
        builds: 0,
        zoom: 1.0,
    };
    let mut rd = Driver::new(
        v_read,
        Ui::new(Look::StudioDark),
        Size::new(400.0, 260.0),
        1.0,
    );
    rd.advance(0.016);
    let b0 = rd.view().builds;
    rd.resize(600.0, 300.0, 1.0);
    rd.advance(0.016);
    assert_eq!(
        rd.view().builds,
        b0 + 1,
        "layout_read view must rebuild on resize"
    );

    // 3. Steady pure resize allocates 0 times (after 2 warmup resizes populate sized_cache + command vec capacity).
    let mut dr = Driver::new(
        v0.clone(),
        Ui::new(Look::StudioDark),
        Size::new(400.0, 260.0),
        1.0,
    );
    dr.advance(0.016);
    for &(rw, rh) in &[
        (480.0, 300.0),
        (400.0, 260.0),
        (480.0, 300.0),
        (400.0, 260.0),
    ] {
        dr.resize(rw, rh, 1.0);
        dr.advance(0.016);
    }
    let (resize_allocs, _) = measure_allocs(|| {
        dr.resize(480.0, 300.0, 1.0);
        dr.advance(0.016);
        dr.resize(400.0, 260.0, 1.0);
        dr.advance(0.016);
    });
    assert_eq!(
        resize_allocs, 0,
        "steady pure resize must allocate 0 times (got {resize_allocs})"
    );

    // 4. Steady Font::clone + text_str + text_fmt (<= 22B) + 2-stop fill_gradient + PAINT_POOL + ColorRampAtlas::bake_ramp = 0 allocs.
    let mut ui = Ui::new(Look::StudioDark);
    let build_fx = |u: &mut Ui, v: f32| {
        let g = Gradient::linear(
            Point { x: 0.0, y: 0.0 },
            Point { x: 0.0, y: 72.0 },
            [
                ColorStop {
                    offset: 0.0,
                    rgba: [0.9, v, 0.2, 1.0],
                },
                ColorStop {
                    offset: 1.0,
                    rgba: [0.1, 0.2, 0.5, 1.0],
                },
            ],
        );
        let tile = block(110.0, 72.0)
            .radius(12.0)
            .shadow(0.0, 6.0, 14.0, 0.0, Color::oklcha(0.0, 0.0, 0.0, 0.55))
            .fill_gradient(g);
        let lbl = text_str("GAIN").font(font.clone()).text_size(12.0);
        let val = text_fmt(format_args!("{:.2} dB", v))
            .font(font.clone())
            .text_size(12.0);
        let root = col([tile, lbl, val]);
        let _ = u.frame(root, Some(Size::new(300.0, 200.0)), Input::default(), 0.016);
    };
    build_fx(&mut ui, 0.2);
    build_fx(&mut ui, 0.8);
    let (fx_allocs, _) = measure_allocs(|| {
        build_fx(&mut ui, 0.2);
        build_fx(&mut ui, 0.8);
    });
    assert_eq!(
        fx_allocs, 0,
        "steady gradient + Font::clone + text_str/text_fmt frame must allocate 0 times (got {fx_allocs})"
    );

    // 5. ColorRampAtlas::bake_ramp hit & eviction allocate 0 times once warm.
    let mut atlas = ColorRampAtlas::new();
    for i in 0..ColorRampAtlas::MAX_ROWS {
        let t = i as f32 / 256.0;
        atlas.bake_ramp(&[
            GpuStop::new(0.0, LinearRgba::new(t, 0.1, 0.2, 1.0)),
            GpuStop::new(1.0, LinearRgba::new(0.2, t, 0.8, 1.0)),
        ]);
    }
    atlas.clear_dirty();
    let (ramp_allocs, _) = measure_allocs(|| {
        // Hit existing row 0
        atlas.bake_ramp(&[
            GpuStop::new(0.0, LinearRgba::new(0.0, 0.1, 0.2, 1.0)),
            GpuStop::new(1.0, LinearRgba::new(0.2, 0.0, 0.8, 1.0)),
        ]);
        // Evict & overwrite row 0 with brand-new ramp
        atlas.bake_ramp(&[
            GpuStop::new(0.0, LinearRgba::new(0.99, 0.1, 0.2, 1.0)),
            GpuStop::new(1.0, LinearRgba::new(0.2, 0.99, 0.8, 1.0)),
        ]);
    });
    assert_eq!(
        ramp_allocs, 0,
        "warm ColorRampAtlas::bake_ramp hit & evict must allocate 0 times (got {ramp_allocs})"
    );
}

#[test]
fn reuse_root_preserved_when_read_rects_unchanged_and_diff_handles_len_change() {
    #[derive(Clone)]
    struct RectReaderView {
        builds: usize,
        badge: bool,
        changed: bool,
    }
    impl View for RectReaderView {
        fn changed(&mut self) -> bool {
            std::mem::replace(&mut self.changed, false)
        }
        fn build(&mut self, ui: &mut Ui) -> El {
            self.builds += 1;
            let _fixed = ui.rect("fixed_box");
            let hdr_w = ui.rect("header_bar").map_or(0.0, |r| r.w);
            let mut items = vec![
                block(120.0, 40.0)
                    .id("fixed_box")
                    .fill(Color::oklch(0.3, 0.05, 220.0)),
                block(Len::Fill, 24.0).id("header_bar").fill(Color::oklch(
                    if hdr_w > 450.0 { 0.6 } else { 0.4 },
                    0.1,
                    140.0,
                )),
            ];
            for i in 0..12 {
                items.push(block(40.0, 10.0).fill(Color::oklch(
                    0.22 + i as f32 * 0.02,
                    0.02,
                    260.0,
                )));
            }
            if self.badge {
                items.push(
                    block(16.0, 16.0)
                        .id("badge")
                        .fill(Color::oklch(0.8, 0.2, 30.0)),
                );
            }
            col(items)
                .gap(2.0)
                .pad(6.0)
                .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    let v0 = RectReaderView {
        builds: 0,
        badge: false,
        changed: true,
    };
    let mut fast = Driver::new(
        v0.clone(),
        Ui::new(Look::StudioDark),
        Size::new(400.0, 300.0),
        1.0,
    );
    let mut twin = Driver::new(v0, Ui::new(Look::StudioDark), Size::new(400.0, 300.0), 1.0);
    // Warm up 2 frames so initial `None -> Some(rect)` settles.
    for _ in 0..2 {
        fast.view_mut().changed = true;
        twin.view_mut().changed = true;
        assert!(fast.advance(0.016).is_some());
        assert!(twin.advance(0.016).is_some());
    }

    // Height-only resize: neither `fixed_box` nor `header_bar` changes rect -> reuse_root must skip build!
    let b0 = fast.view().builds;
    let t0 = fast.ui().clock_s();
    fast.resize(400.0, 380.0, 1.0);
    twin.resize(400.0, 380.0, 1.0);
    twin.mark_dirty();
    assert!(fast.advance(0.016).is_some());
    assert!(twin.advance(0.016).is_some());
    assert_eq!(
        fast.view().builds,
        b0,
        "height-only resize with unchanged read rects must preserve reuse_root"
    );
    assert!(
        (fast.ui().clock_s() - (t0 + 0.016)).abs() < 1e-9,
        "must advance dt exactly once"
    );
    assert_eq!(
        render_driver_scene(fast.ui().scene(), 400, 380),
        render_driver_scene(twin.ui().scene(), 400, 380)
    );

    // Width resize: `header_bar` width changes -> MUST rebuild once (no double dt) and match twin!
    let b1 = fast.view().builds;
    let t1 = fast.ui().clock_s();
    fast.resize(520.0, 380.0, 1.0);
    twin.resize(520.0, 380.0, 1.0);
    twin.mark_dirty();
    assert!(fast.advance(0.016).is_some());
    assert!(twin.advance(0.016).is_some());
    assert_eq!(
        fast.view().builds,
        b1 + 1,
        "width resize changing header_bar rect must rebuild once"
    );
    assert!(
        (fast.ui().clock_s() - (t1 + 0.016)).abs() < 1e-9,
        "rebuild after rect check must advance dt once"
    );
    assert_eq!(
        render_driver_scene(fast.ui().scene(), 520, 380),
        render_driver_scene(twin.ui().scene(), 520, 380)
    );

    // DiffScratch length-change partial damage: stabilize header_bar color, then toggle a 16x16 badge at end of scene.
    fast.view_mut().changed = true;
    assert!(fast.advance(0.016).is_some());
    let mut inc_ren = SoftwareRenderer::new(520, 380);
    let mut inc_px = Pixmap::new(520, 380);
    inc_ren.render_scene_scaled(fast.ui().scene(), 1.0, &mut inc_px);

    fast.view_mut().badge = true;
    fast.view_mut().changed = true;
    assert!(fast.advance(0.016).is_some());
    inc_ren.render_scene_scaled(fast.ui().scene(), 1.0, &mut inc_px);
    let dmg_area: f32 = inc_ren.last_damage_rects().iter().map(|r| r.w * r.h).sum();
    assert!(
        dmg_area > 0.0 && dmg_area < (520.0 * 380.0) * 0.05,
        "badge add should produce tight partial damage, got {dmg_area} px^2"
    );
    assert_eq!(
        inc_px,
        render_driver_scene(fast.ui().scene(), 520, 380),
        "incremental badge-add render must match fresh full render"
    );

    // Removing the badge must also produce tight partial damage and match fresh render bit-for-bit.
    fast.view_mut().badge = false;
    fast.view_mut().changed = true;
    assert!(fast.advance(0.016).is_some());
    inc_ren.render_scene_scaled(fast.ui().scene(), 1.0, &mut inc_px);
    let dmg_rm: f32 = inc_ren.last_damage_rects().iter().map(|r| r.w * r.h).sum();
    assert!(
        dmg_rm > 0.0 && dmg_rm < (520.0 * 380.0) * 0.05,
        "badge remove should produce tight partial damage, got {dmg_rm} px^2"
    );
    assert_eq!(
        inc_px,
        render_driver_scene(fast.ui().scene(), 520, 380),
        "incremental badge-remove render must match fresh full render"
    );
}

fn render_driver_scene(scene: &morf::ResolvedScene, w: u32, h: u32) -> Pixmap {
    let mut r = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);
    r.render_scene_scaled(scene, 1.0, &mut px);
    px
}
