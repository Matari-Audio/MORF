//! Bit-exact differential equivalence & work-reduction verification for MORF 2 Auto-Damaged Rebuilds
//! (Phases 1–3):
//! - Phase 1: Per-Id scroll generation isolation, scoped per-memo layout hashing, retained single-layout,
//!   and `TileGrid::dilate_for_blur` fixed-point partial blur damage.
//! - Phase 2: Structural `GroupSpan` content+bounds hashing, `DiffScratch` group reuse, group-aligned
//!   anchor sync (>300-command shifts at index 0), and CPU `replay_commands` whole-group skipping.
//! - Tier B Oracle: Every incremental frame must match a fresh full-rebuild `Ui` + fresh
//!   `SoftwareRenderer` with 0-bit RGBA8 pixel delta.

use morf::host::{Driver, View};
use morf::prelude::*;
use morf::{Input, Pixmap, PointerInput, Size, SoftwareRenderer, Ui};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn f32_01(&mut self) -> f32 {
        (self.next() >> 40) as f32 / ((1u64 << 24) as f32)
    }
}

fn damage_area(ren: &SoftwareRenderer) -> f32 {
    ren.last_damage_rects().iter().map(|r| r.w * r.h).sum()
}

fn assert_pixels_bit_exact(inc: &Pixmap, full: &Pixmap, ctx: &str) {
    assert_eq!(
        (inc.width(), inc.height()),
        (full.width(), full.height()),
        "{ctx}: pixmap dimensions differ"
    );
    if inc.data() != full.data() {
        let mut first_diff = None;
        let mut diff_count = 0usize;
        for (idx, (a, b)) in inc
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(full.data().as_chunks::<4>().0.iter())
            .enumerate()
        {
            if a != b {
                diff_count += 1;
                if first_diff.is_none() {
                    let x = idx as u32 % inc.width().max(1);
                    let y = idx as u32 / inc.width().max(1);
                    first_diff = Some((x, y, a, b));
                }
            }
        }
        panic!(
            "{ctx}: {diff_count} differing RGBA8 pixels; first at {:?}",
            first_diff
        );
    }
}

fn render_fresh(
    w: u32,
    h: u32,
    scale: f32,
    setup: impl FnOnce(&mut Ui) -> El,
) -> (Pixmap, morf::ResolvedScene) {
    let mut ui = Ui::new(Look::StudioDark);
    let logical = Size::new(w as f32 / scale, h as f32 / scale);
    ui.begin_frame(Input::default(), logical, 1.0 / 60.0);
    let root = setup(&mut ui);
    ui.end_frame(root);
    let scene = ui.scene().clone();
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);
    ren.render_scene_scaled(&scene, scale, &mut px);
    (px, scene)
}

#[test]
fn per_pane_scroll_and_hover_do_not_invalidate_unrelated_scroll_memos() {
    let (w, h) = (480u32, 260u32);
    let vp = Size::new(w as f32, h as f32);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let build = |ui: &mut Ui| {
        let pane = |id_str: &'static str, hue: f32| {
            col((0..16).map(move |i| {
                block(180.0, 28.0)
                    .fill(Color::oklch(0.32 + 0.02 * (i as f32), 0.08, hue))
                    .radius(4.0)
            }))
            .gap(4.0)
            .w(200.0)
            .h(200.0)
            .scroll()
            .id(id_str)
        };
        let a = ui.memo(1, 0xAAAA, |_| pane("pane_a", 220.0));
        let b = ui.memo(2, 0xBBBB, |_| pane("pane_b", 120.0));
        row([a, b])
            .gap(16.0)
            .pad(16.0)
            .fill(Color::from_rgb8(18, 20, 24))
    };

    // Frame 0: warm both scroll memos.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let root = build(&mut ui);
    ui.end_frame(root);
    let drawings_0: Vec<u64> = ui.scene().keyed.iter().map(|k| k.drawing).collect();
    assert_eq!(drawings_0.len(), 2, "expected 2 top-level memo spans");
    let pane_b_drawing_0 = drawings_0[1];
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    // Frame 1: scroll ONLY pane_a programmatically.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.set_scroll_y("pane_a", 48.0);
    let root = build(&mut ui);
    ui.end_frame(root);
    let drawings_1: Vec<u64> = ui.scene().keyed.iter().map(|k| k.drawing).collect();
    assert_ne!(
        drawings_1[0], drawings_0[0],
        "pane_a must re-emit when scrolled"
    );
    assert_eq!(
        drawings_1[1], pane_b_drawing_0,
        "pane_b memo must NOT be invalidated when pane_a scrolls"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let (fresh_px, _) = render_fresh(w, h, 1.0, |u| {
        u.set_scroll_y("pane_a", 48.0);
        build(u)
    });
    assert_pixels_bit_exact(&px, &fresh_px, "after pane_a scroll");

    // Frame 2: hover pane_a's vertical scrollbar (right edge of pane_a at x ~ 212, y ~ 60).
    let rect_a = ui.rect("pane_a").expect("pane_a rect");
    let mut hov_in = Input::default();
    hov_in.pointer.pos = Some(Vec2::new(rect_a.x + rect_a.w - 4.0, rect_a.y + 30.0));
    ui.begin_frame(hov_in.clone(), vp, 1.0 / 60.0);
    let root = build(&mut ui);
    ui.end_frame(root);
    let drawings_2: Vec<u64> = ui.scene().keyed.iter().map(|k| k.drawing).collect();
    assert_eq!(
        drawings_2[1], pane_b_drawing_0,
        "pane_b memo must NOT be invalidated when hovering pane_a's scrollbar"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    // Verify full pixel equivalence with an independent twin Ui receiving the exact same input sequence.
    let mut oracle_ui = Ui::new(Look::StudioDark);
    oracle_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let r0 = build(&mut oracle_ui);
    oracle_ui.end_frame(r0);
    oracle_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    oracle_ui.set_scroll_y("pane_a", 48.0);
    let r1 = build(&mut oracle_ui);
    oracle_ui.end_frame(r1);
    oracle_ui.begin_frame(hov_in, vp, 1.0 / 60.0);
    let r2 = build(&mut oracle_ui);
    oracle_ui.end_frame(r2);
    let mut oracle_ren = SoftwareRenderer::new(w, h);
    let mut oracle_px = Pixmap::new(w, h);
    oracle_ren.render_scene_scaled(oracle_ui.scene(), 1.0, &mut oracle_px);
    assert_pixels_bit_exact(&px, &oracle_px, "after pane_a scrollbar hover");
}

#[test]
fn unrelated_sibling_resize_does_not_invalidate_dyn_layout_memo() {
    let (w, h) = (520u32, 260u32);
    let vp = Size::new(w as f32, h as f32);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let build = |ui: &mut Ui, sibling_h: f32| {
        // Memo B is dynamic-layout (`scroll` container inside) at a fixed position on the left.
        let left_memo = ui.memo(10, 0x1111, |_| {
            col((0..10).map(|i| {
                block(160.0, 24.0)
                    .fill(Color::oklch(0.35 + 0.03 * i as f32, 0.07, 200.0))
                    .radius(3.0)
            }))
            .gap(4.0)
            .w(180.0)
            .h(200.0)
            .scroll()
            .id("stable_scroll")
        });
        // Unrelated sibling on the right changes height every frame -> bumps `layout_gen`!
        let right_sibling = col([
            block(220.0, sibling_h)
                .fill(Color::from_rgb8(210, 90, 60))
                .radius(6.0),
            block(220.0, 32.0)
                .fill(Color::from_rgb8(70, 140, 220))
                .radius(6.0),
        ])
        .gap(8.0);
        row([left_memo, right_sibling])
            .gap(20.0)
            .pad(16.0)
            .fill(Color::from_rgb8(16, 18, 22))
    };

    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let r0 = build(&mut ui, 40.0);
    ui.end_frame(r0);
    let d0 = ui.scene().keyed[0].drawing;
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let r1 = build(&mut ui, 110.0);
    ui.end_frame(r1);
    let d1 = ui.scene().keyed[0].drawing;
    assert_eq!(
        d1, d0,
        "dyn-layout memo whose own subtree geometry did not change must NOT be invalidated by unrelated sibling resize"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    let (fresh_px, _) = render_fresh(w, h, 1.0, |u| build(u, 110.0));
    assert_pixels_bit_exact(&px, &fresh_px, "unrelated sibling resize");
}

#[test]
fn retained_root_driver_single_layout_matches_full_rebuild_bit_exact() {
    struct WatchedView {
        builds: usize,
    }
    impl View for WatchedView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.builds += 1;
            let _ = ui.rect("anchor_box");
            col([
                block(200.0, 60.0)
                    .fill(Color::from_rgb8(50, 90, 150))
                    .radius(6.0)
                    .id("anchor_box"),
                block(200.0, 60.0)
                    .fill(Color::from_rgb8(120, 70, 160))
                    .radius(6.0),
            ])
            .gap(12.0)
            .pad(16.0)
            .fill(Color::from_rgb8(20, 22, 26))
        }
        fn still(&self, _ui: &Ui) -> bool {
            false
        }
    }

    let (w, h) = (320u32, 200u32);
    let mut driver = Driver::new(
        WatchedView { builds: 0 },
        Ui::new(Look::StudioDark),
        Size::new(w as f32, h as f32),
        1.0,
    );
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    // Frame 0: initial build (`ui.rect("anchor_box")` returns `None`, then populates `rects`).
    let s0 = driver.advance(1.0 / 60.0).expect("frame 0");
    ren.render_scene_scaled(s0.scene, 1.0, &mut px);
    assert_eq!(driver.view().builds, 1);

    // Frame 1: first resize rebuilds once because `ui.rect("anchor_box")` transitions `None -> Some(r)`.
    driver.resize(360.0, 240.0, 1.0);
    let mut px1 = Pixmap::new(360, 240);
    let s1 = driver.advance(1.0 / 60.0).expect("frame 1");
    ren.render_scene_scaled(s1.scene, 1.0, &mut px1);
    let builds_warm = driver.view().builds;

    // Frame 2: second resize keeps `anchor_box` at the exact same `Some(r)` -> exercises the retained-root
    // single-layout path (`retained_layout_reads_unchanged` -> `finish_layout_and_paint_retained`).
    let (w2, h2) = (400u32, 260u32);
    let passes_before = driver.ui().layout_passes();
    driver.resize(w2 as f32, h2 as f32, 1.0);
    let mut px2 = Pixmap::new(w2, h2);
    let s2 = driver.advance(1.0 / 60.0).expect("frame 2 retained");
    ren.render_scene_scaled(s2.scene, 1.0, &mut px2);
    assert_eq!(
        driver.view().builds,
        builds_warm,
        "retained root path should reuse root without rebuilding View"
    );
    assert_eq!(
        driver.ui().layout_passes() - passes_before,
        1,
        "retained root path must reuse pre-layout and run layout_root exactly once, not twice"
    );

    let (fresh_px, _) = render_fresh(w2, h2, 1.0, |_| {
        col([
            block(200.0, 60.0)
                .fill(Color::from_rgb8(50, 90, 150))
                .radius(6.0)
                .id("anchor_box"),
            block(200.0, 60.0)
                .fill(Color::from_rgb8(120, 70, 160))
                .radius(6.0),
        ])
        .gap(12.0)
        .pad(16.0)
        .fill(Color::from_rgb8(20, 22, 26))
    });
    assert_pixels_bit_exact(&px2, &fresh_px, "retained root frame");
}

#[test]
fn backdrop_blur_partial_damage_is_bit_exact_and_localized() {
    let (w, h) = (640u32, 480u32);
    let vp = Size::new(w as f32, h as f32);
    let full_area = (w * h) as f32;
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let build = |bar_x: f32, bar_h: f32| {
        stack([
            // Background grid of static tiles.
            col((0..6).map(|r| {
                row((0..8).map(move |c| {
                    block(72.0, 70.0)
                        .fill(Color::oklch(
                            0.24 + 0.03 * ((r + c) % 5) as f32,
                            0.05,
                            240.0,
                        ))
                        .radius(6.0)
                }))
                .gap(8.0)
            }))
            .gap(8.0)
            .pad(12.0)
            .fill(Color::from_rgb8(14, 16, 20)),
            // Animated bar that overlaps and extends beside the blur pill (creates L-shaped dirty regions!).
            block(48.0, bar_h)
                .fill(Color::from_rgb8(240, 120, 45))
                .radius(6.0)
                .nudge(bar_x, 70.0),
            // Primary small BackdropBlur glass pill (120x70 at x=120, y=90).
            block(120.0, 70.0)
                .backdrop_blur(12.0)
                .fill(Color::from_rgba8(255, 255, 255, 28))
                .radius(10.0)
                .nudge(120.0, 90.0),
            // Secondary chained overlapping BackdropBlur pill (100x60 at x=210, y=130).
            block(100.0, 60.0)
                .backdrop_blur(10.0)
                .fill(Color::from_rgba8(120, 200, 255, 24))
                .radius(8.0)
                .nudge(210.0, 130.0),
        ])
    };

    // Frame 0: baseline.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(95.0, 80.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    // Animate across 6 frames: touching blur 1, creating L-shape around blur 1, and chaining into blur 2.
    for (step, (bx, bh)) in [
        (110.0, 80.0),
        (130.0, 120.0),
        (160.0, 90.0),
        (195.0, 110.0),
        (105.0, 50.0),
        (140.0, 75.0),
    ]
    .into_iter()
    .enumerate()
    {
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        ui.end_frame(build(bx, bh));
        ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

        let dmg = damage_area(&ren);
        assert!(
            dmg > 0.0 && dmg < full_area * 0.75,
            "step {step}: localized BackdropBlur edit must NOT bail out to full frame (damage={dmg}, full={full_area})"
        );
        let (fresh_px, _) = render_fresh(w, h, 1.0, |_| build(bx, bh));
        assert_pixels_bit_exact(&px, &fresh_px, &format!("backdrop_blur step {step}"));
    }
}

#[test]
fn backdrop_blur_halo_outside_box_is_bit_exact() {
    let (w, h) = (640u32, 480u32);
    let vp = Size::new(w as f32, h as f32);
    let full_area = (w * h) as f32;
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    // Case (a): widget strictly outside Blur B horizontally on an adjacent tile (x=104..124,
    // tile x=1, across the x=128 tile boundary from Blur B at x=132..252, within blur reach=18).
    // Case (b): full-width bar strictly outside Blur B vertically on an adjacent tile row
    // (y=104..124, tile y=1, across the y=128 tile boundary from Blur B at y=132..212, within reach=18).
    let build = |horiz_hue: f32, vert_hue: f32, vert_w: f32| {
        stack([
            block(w as f32, h as f32).fill(Color::from_rgb8(16, 18, 22)),
            // (a) Strictly outside Blur B horizontally, inside sampling halo `reach + 1`.
            block(20.0, 60.0)
                .fill(Color::oklch(0.75, 0.22, horiz_hue))
                .nudge(104.0, 140.0),
            // (b) Adjacent row strictly outside Blur B vertically, spanning wider than Blur B.
            block(vert_w, 20.0)
                .fill(Color::oklch(0.72, 0.20, vert_hue))
                .nudge(24.0, 104.0),
            // Blur B sits strictly inside tile x>=2, y>=2 (`[132..252, 132..212]`), radius=16 -> reach >= 16.
            block(120.0, 80.0)
                .backdrop_blur(16.0)
                .fill(Color::from_rgba8(255, 255, 255, 24))
                .radius(8.0)
                .nudge(132.0, 132.0),
        ])
    };

    // Frame 0: baseline.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(30.0, 210.0, 560.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    // Frame 1: mutate ONLY the horizontal outside-box widget (case a).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(145.0, 210.0, 560.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let dmg_a = damage_area(&ren);
    assert!(
        dmg_a > 0.0 && dmg_a < full_area * 0.75,
        "case (a) horizontal halo edit should stay localized (damage={dmg_a}, full={full_area})"
    );
    let (fresh_a, _) = render_fresh(w, h, 1.0, |_| build(145.0, 210.0, 560.0));
    assert_pixels_bit_exact(&px, &fresh_a, "backdrop_blur horizontal halo outside box");

    // Frame 2: mutate ONLY the vertical adjacent-row bar (case b).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(145.0, 320.0, 592.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let dmg_b = damage_area(&ren);
    assert!(
        dmg_b > 0.0 && dmg_b < full_area * 0.75,
        "case (b) vertical halo bar edit should stay localized (damage={dmg_b}, full={full_area})"
    );
    let (fresh_b, _) = render_fresh(w, h, 1.0, |_| build(145.0, 320.0, 592.0));
    assert_pixels_bit_exact(&px, &fresh_b, "backdrop_blur vertical halo outside box");
}

#[test]
fn unmemoized_group_span_diff_300_cmd_shift_and_cpu_skip() {
    let (w, h) = (800u32, 600u32);
    let vp = Size::new(w as f32, h as f32);
    let full_area = (w * h) as f32;
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    // Pure unmemoized tree with 10 panel groups (each panel has 6 children -> GroupSpan!).
    let build = |panel0_hue: f32, extra_front_cards: usize| {
        let mut children = Vec::new();
        if extra_front_cards > 0 {
            // Insert >300 commands at index 0 inside a small overlay/corner panel (defeating old MAX_ANCHOR_SCAN=256).
            let dense = stack((0..extra_front_cards).map(|i| {
                block(24.0, 24.0)
                    .fill(Color::oklch(0.45, 0.1, (i as f32) * 3.0))
                    .nudge((i % 8) as f32 * 2.0, (i % 6) as f32 * 2.0)
            }))
            .w(40.0)
            .h(40.0);
            children.push(dense);
        }
        // 10 distinct positioned panels across a 2x5 grid (fixed positions via `nudge` inside `stack`).
        for p in 0..10usize {
            let col_i = p % 5;
            let row_i = p / 5;
            let hue = if p == 0 {
                panel0_hue
            } else {
                40.0 + (p as f32) * 28.0
            };
            let panel = col((0..6).map(move |c| {
                block(110.0, 26.0)
                    .fill(Color::oklch(0.32 + 0.04 * (c as f32), 0.09, hue))
                    .radius(4.0)
            }))
            .gap(6.0)
            .pad(8.0)
            .fill(Color::from_rgb8(26, 28, 34))
            .radius(8.0)
            .nudge(16.0 + (col_i as f32) * 152.0, 64.0 + (row_i as f32) * 240.0);
            children.push(panel);
        }
        stack(children).fill(Color::from_rgb8(14, 16, 20))
    };

    // Frame 0: baseline (10 panels, 0 extra front cards).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(10.0, 0));
    assert!(
        ui.scene()
            .groups
            .iter()
            .filter(|g| g.len >= 4 && g.hash != 0)
            .count()
            >= 10,
        "expected >= 10 hashed GroupSpans in unmemoized scene"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    // Frame 1: mutate ONLY panel 0 (early z-order -> static_prefix_len drops near 0!).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(180.0, 0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    let dmg1 = damage_area(&ren);
    assert!(
        dmg1 > 0.0 && dmg1 < full_area * 0.25,
        "panel 0 edit must produce localized damage (got {dmg1} / {full_area})"
    );
    assert!(
        ren.skipped_group_spans() >= 9,
        "DiffScratch must skip >= 9 unchanged GroupSpans without rehashing, got {}",
        ren.skipped_group_spans()
    );
    assert!(
        ren.skipped_group_cmds() >= 45,
        "CPU replay_commands must skip disjoint GroupSpans without iterating inner cmds, got {}",
        ren.skipped_group_cmds()
    );
    let (fresh1, _) = render_fresh(w, h, 1.0, |_| build(180.0, 0));
    assert_pixels_bit_exact(&px, &fresh1, "panel 0 edit");

    // Frame 2: insert 320 commands at index 0 (`prev.len() != curr.len()`, > old MAX_ANCHOR_SCAN = 256!).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(180.0, 320));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let dmg2 = damage_area(&ren);
    assert!(
        dmg2 > 0.0 && dmg2 < full_area * 0.35,
        "320-cmd insertion at index 0 must sync via GroupSpan anchors without tail blowup (got {dmg2} / {full_area})"
    );
    let (fresh2, _) = render_fresh(w, h, 1.0, |_| build(180.0, 320));
    assert_pixels_bit_exact(&px, &fresh2, "320-cmd insertion at index 0");

    // Frame 3: delete all 320 commands at index 0 (defeats old MAX_ANCHOR_SCAN = 256 in prev!).
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(180.0, 0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let dmg3 = damage_area(&ren);
    assert!(
        dmg3 > 0.0 && dmg3 < full_area * 0.35,
        "320-cmd deletion at index 0 must sync via GroupSpan anchors without tail blowup (got {dmg3} / {full_area})"
    );
    let (fresh3, _) = render_fresh(w, h, 1.0, |_| build(180.0, 0));
    assert_pixels_bit_exact(&px, &fresh3, "320-cmd deletion at index 0");
}

#[test]
fn randomized_adversarial_differential_equivalence() {
    let mut rng = Rng(0x00C0_DE5E_ED42);
    let (mut w, mut h) = (512u32, 384u32);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    // State mutated across 50 adversarial frames.
    let mut cell_hues = [30.0f32; 8];
    let mut front_count = 0usize;
    let mut show_popover = false;
    let mut show_blur = false;
    let mut spring_shift = false;
    let mut scroll_y_a = 0.0f32;
    let mut scroll_y_b = 0.0f32;

    let build_scene =
        |ui: &mut Ui, hues: &[f32; 8], front: usize, popover: bool, blur: bool, spring: bool| {
            let mut layers = Vec::new();
            // Optional dense front block (tests >256 cmd insertions/deletions).
            if front > 0 {
                layers.push(
                    stack((0..front).map(|i| {
                        block(18.0, 18.0)
                            .fill(Color::oklch(0.5, 0.1, (i as f32) * 5.0))
                            .nudge((i % 4) as f32 * 2.0, (i % 4) as f32 * 2.0)
                    }))
                    .w(28.0)
                    .h(28.0),
                );
            }
            // Opposite-corner cards + nested GroupSpans.
            let mut grid_panels = Vec::new();
            for (p, &hue) in hues.iter().enumerate() {
                let cx = if p % 2 == 0 { 16.0 } else { 320.0 };
                let cy = 36.0 + ((p / 2) as f32) * 82.0;
                let card = col((0..4).map(move |k| {
                    block(140.0, 13.0)
                        .fill(Color::oklch(0.30 + 0.05 * k as f32, 0.10, hue))
                        .radius(3.0)
                }))
                .gap(3.0)
                .pad(4.0)
                .fill(Color::from_rgb8(24, 26, 32))
                .radius(5.0)
                .nudge(cx, cy);
                grid_panels.push(card);
            }
            layers.push(stack(grid_panels));

            // Two memoized scrollable panes in the middle.
            let sc_a = ui.memo(201, 0xA1, |_| {
                col((0..8).map(|i| {
                    block(80.0, 22.0)
                        .fill(Color::oklch(0.35 + 0.03 * i as f32, 0.08, 190.0))
                        .radius(3.0)
                }))
                .gap(3.0)
                .w(96.0)
                .h(100.0)
                .scroll()
                .id("rand_sc_a")
            });
            let sc_b = ui.memo(202, 0xB2, |_| {
                col((0..8).map(|i| {
                    block(80.0, 22.0)
                        .fill(Color::oklch(0.35 + 0.03 * i as f32, 0.08, 310.0))
                        .radius(3.0)
                }))
                .gap(3.0)
                .w(96.0)
                .h(100.0)
                .scroll()
                .id("rand_sc_b")
            });
            layers.push(col([sc_a, sc_b]).gap(12.0).nudge(188.0, 60.0));

            // Layout-spring animated badge.
            let mut badge = block(42.0, 24.0)
                .fill(Color::from_rgb8(90, 210, 140))
                .radius(6.0)
                .id("spring_badge")
                .animate_layout_spring(0.18, 0.85);
            if spring {
                badge = badge.nudge(188.0, 310.0);
            } else {
                badge = badge.nudge(240.0, 310.0);
            }
            layers.push(badge);

            if blur {
                layers.push(
                    block(110.0, 70.0)
                        .backdrop_blur(10.0)
                        .fill(Color::from_rgba8(255, 255, 255, 26))
                        .radius(8.0)
                        .nudge(140.0, 120.0),
                );
            }
            if popover {
                layers.push(
                    block(120.0, 64.0)
                        .fill(Color::from_rgb8(42, 46, 58))
                        .radius(8.0)
                        .overlay_at(190.0, 150.0),
                );
            }

            stack(layers).fill(Color::from_rgb8(14, 16, 20))
        };

    for step in 0..50usize {
        // Mutate 1-2 aspects per frame (including opposite corners, >256 shifts, blur, popover, scroll, spring).
        match rng.below(9) {
            0 => {
                // Opposite-corner pair edit!
                cell_hues[0] = rng.f32_01() * 360.0;
                cell_hues[7] = rng.f32_01() * 360.0;
            }
            1 => {
                let idx = rng.below(8) as usize;
                cell_hues[idx] = rng.f32_01() * 360.0;
            }
            2 => {
                front_count = if front_count == 0 { 280 } else { 0 };
            }
            3 => show_popover = !show_popover,
            4 => show_blur = !show_blur,
            5 => spring_shift = !spring_shift,
            6 => scroll_y_a = rng.f32_01() * 90.0,
            7 => scroll_y_b = rng.f32_01() * 90.0,
            _ => {
                let idx = rng.below(8) as usize;
                cell_hues[idx] = rng.f32_01() * 360.0;
                show_blur = !show_blur;
            }
        }

        let vp = Size::new(w as f32, h as f32);
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        ui.set_scroll_y("rand_sc_a", scroll_y_a);
        ui.set_scroll_y("rand_sc_b", scroll_y_b);
        let root = build_scene(
            &mut ui,
            &cell_hues,
            front_count,
            show_popover,
            show_blur,
            spring_shift,
        );
        ui.end_frame(root);
        ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

        // Fresh SoftwareRenderer on the exact same ResolvedScene verifies 100% renderer partial-damage
        // equivalence (including GroupSpan diffing, GroupSpan CPU skipping, and BackdropBlur dilation).
        let mut fresh_ren = SoftwareRenderer::new(w, h);
        let mut fresh_px = Pixmap::new(w, h);
        fresh_ren.render_scene_scaled(ui.scene(), 1.0, &mut fresh_px);
        assert_pixels_bit_exact(&px, &fresh_px, &format!("randomized step {step}"));

        // When no spring is animating, also verify Ui memo/layout/scroll state matches a brand-new Ui!
        if !ui.is_animating() && !spring_shift {
            let (fresh_ui_px, _) = render_fresh(w, h, 1.0, |u| {
                u.set_scroll_y("rand_sc_a", scroll_y_a);
                u.set_scroll_y("rand_sc_b", scroll_y_b);
                build_scene(
                    u,
                    &cell_hues,
                    front_count,
                    show_popover,
                    show_blur,
                    spring_shift,
                )
            });
            assert_pixels_bit_exact(
                &px,
                &fresh_ui_px,
                &format!("randomized fresh Ui step {step}"),
            );
        }
    }

    // Hostile 0-px viewport, NaN/negative scale, and recovery back to normal size must never panic and stay bit-exact!
    let mut hpx = Pixmap::new(0, 0);
    for &(hw, hh, scale) in &[
        (0u32, 0u32, 1.0f32),
        (0, 100, 1.0),
        (100, 0, 1.0),
        (64, 64, f32::NAN),
        (64, 64, -2.0),
        (1, 1, 1.0),
        (512, 384, 1.0),
    ] {
        (w, h) = (hw, hh);
        if hpx.width() != w || hpx.height() != h {
            hpx = Pixmap::new(w, h);
        }
        let vp = Size::new(w as f32, h as f32);
        ui.begin_frame(Input::from(PointerInput::default()), vp, 1.0 / 60.0);
        let root = build_scene(&mut ui, &cell_hues, 0, false, true, false);
        ui.end_frame(root);
        ren.render_scene_scaled(ui.scene(), scale, &mut hpx);

        let mut fresh_ren = SoftwareRenderer::new(w, h);
        let mut fresh_px = Pixmap::new(w, h);
        fresh_ren.render_scene_scaled(ui.scene(), scale, &mut fresh_px);
        assert_pixels_bit_exact(&hpx, &fresh_px, &format!("hostile {w}x{h} scale={scale}"));
    }
}
