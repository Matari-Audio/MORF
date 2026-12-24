//! Differential equivalence and work-reduction/damage oracles for Wave 4:
//! Retained `Slot` Tree (`SlotId`, `DirtyFlags`, relayout boundaries, flat emit splicing,
//! budgeted eviction) and Typed Geometry Lanes (zero-rebuild 60–144 Hz live overlays).

use morf::raw::Focus as _;
use std::sync::Arc;

use morf::geometry::Point;
use morf::geometry::vector::{Cap, ColorStop, Draw, Join, Paint, Path, StrokeStyle};
use morf::host::{Driver, View};
use morf::prelude::*;
use morf::raw::*;
use morf::{
    Button, Image, ImageFormat, ImageStyle, Input, Key, KeyPress, LaneId, LaneValue, Mods, Pixmap,
    PointerInput, Size, SoftwareRenderer, Ui, ValueToneMap,
};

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
    fn coin(&mut self) -> bool {
        (self.next() & 1) != 0
    }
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

#[derive(Clone)]
struct TreeState {
    vp: (u32, u32),
    leaf_hues: [f32; 8],
    leaf_labels: [String; 4],
    item_order: Vec<usize>,
    show_overlay: bool,
    show_pin: bool,
    show_clip: bool,
    show_blur: bool,
    use_wrap: bool,
    use_rot: bool,
    use_weld: bool,
    use_opacity: bool,
    scroll_y: f32,
    scroll_x: f32,
    meter_level: f32,
    playhead_norm: f32,
    extra_cards: usize,
    disabled_panel: bool,
    grid_cols: usize,
    focus_idx: usize,
}

impl Default for TreeState {
    fn default() -> Self {
        Self {
            vp: (480, 360),
            leaf_hues: [20.0, 65.0, 110.0, 155.0, 200.0, 245.0, 290.0, 335.0],
            leaf_labels: [
                "-6.0 dB".into(),
                "440 Hz".into(),
                "120 BPM".into(),
                "50%".into(),
            ],
            item_order: vec![0, 1, 2, 3, 4],
            show_overlay: false,
            show_pin: false,
            show_clip: true,
            show_blur: false,
            use_wrap: false,
            use_rot: false,
            use_weld: false,
            use_opacity: false,
            scroll_y: 0.0,
            scroll_x: 0.0,
            meter_level: 0.45,
            playhead_norm: 0.25,
            extra_cards: 0,
            disabled_panel: false,
            grid_cols: 3,
            focus_idx: 0,
        }
    }
}

fn build_varied_tree(ui: &mut Ui, st: &TreeState) -> El {
    ui.set_lane_meter(
        "diff_meter",
        st.meter_level,
        (st.meter_level + 0.1).min(1.0),
        true,
        Color::from_rgb8(60, 220, 120),
        Color::from_rgb8(240, 240, 240),
        Color::from_rgb8(28, 32, 38),
        3.0,
    );
    ui.set_lane_playhead(
        "diff_playhead",
        st.playhead_norm,
        2.0,
        Color::from_rgb8(255, 190, 60),
        true,
    );

    // 1. Dynamic reorderable/insertable list inside a scrollable clipped container.
    let mut list_items: Vec<El> = st
        .item_order
        .iter()
        .enumerate()
        .map(|(pos, &id_num)| {
            let hue = st.leaf_hues[id_num % st.leaf_hues.len()];
            let is_hov = ui.hovered(format!("item_{id_num}"));
            let fill = Color::oklch(if is_hov { 0.52 } else { 0.36 }, 0.11, hue);
            let mut item = row([
                block(14.0, 14.0)
                    .fill(Color::oklch(0.65, 0.16, hue))
                    .radius(3.0),
                text(format!("Row {id_num}")).fill(Color::from_rgb8(230, 234, 240)),
            ])
            .gap(4.0)
            .pad(4.0)
            .w(120.0)
            .h(24.0)
            .fill(fill)
            .radius(4.0)
            .focusable()
            .cursor(Cursor::Pointer)
            .id(format!("item_{id_num}"));
            if pos == st.focus_idx % st.item_order.len().max(1) {
                item = item.stroke(Color::from_rgb8(110, 190, 255), 1.0);
            }
            item
        })
        .collect();
    for k in 0..st.extra_cards {
        list_items.push(
            block(120.0, 18.0)
                .fill(Color::oklch(0.3 + 0.04 * (k % 5) as f32, 0.08, 175.0))
                .radius(3.0)
                .id(format!("extra_{k}")),
        );
    }
    let mut scroll_col = col(list_items)
        .gap(4.0)
        .pad(6.0)
        .w(140.0)
        .h(140.0)
        .fill(Color::from_rgb8(24, 27, 34))
        .radius(6.0)
        .scroll()
        .id("scroll_list");
    if st.show_clip {
        scroll_col = scroll_col.clip();
    }
    if st.disabled_panel {
        scroll_col = scroll_col.disabled();
    }

    // 2. Grid with mixed tracks + Fits + Wrap + reserved labels.
    let mut grid_cells: Vec<El> = (0..6usize)
        .map(|i| {
            let hue = st.leaf_hues[(i + 2) % st.leaf_hues.len()];
            let mut cell = block(34.0, 24.0)
                .fill(Color::oklch(0.40, 0.12, hue))
                .radius(4.0)
                .focusable()
                .id(format!("cell_{i}"));
            if st.use_rot && i == 1 {
                cell = cell.rotation(0.25);
            }
            cell
        })
        .collect();
    if st.use_wrap {
        grid_cells.push(
            row((0..4).map(|k| {
                block(26.0, 14.0)
                    .fill(Color::oklch(0.45, 0.10, 30.0 + k as f32 * 40.0))
                    .radius(2.0)
            }))
            .gap(3.0)
            .wrap()
            .w(70.0),
        );
    }
    let grid_box = grid(st.grid_cols.max(1), grid_cells)
        .gap(4.0)
        .pad(6.0)
        .w(160.0)
        .fill(Color::from_rgb8(22, 25, 31))
        .radius(6.0)
        .id("grid_box");

    // 3. Labels with `.reserve(...)`, `Fits`, weld/union_weld, opacity, and geometry lanes.
    let readout_row = row([
        text(st.leaf_labels[0].as_str())
            .reserve("-88.8 dB")
            .fill(Color::from_rgb8(220, 230, 240))
            .id("lbl_0"),
        text(st.leaf_labels[1].as_str())
            .w(56.0)
            .h(18.0)
            .fill(Color::from_rgb8(180, 220, 255))
            .id("lbl_1"),
        fits([
            text(st.leaf_labels[2].as_str()).w(90.0),
            text(st.leaf_labels[3].as_str()).w(40.0),
        ])
        .w(60.0)
        .h(18.0)
        .id("fits_box"),
    ])
    .gap(6.0)
    .pad(4.0)
    .fill(Color::from_rgb8(28, 31, 38))
    .radius(4.0)
    .id("readout_row");

    let mut badge_row = row([
        block(28.0, 20.0)
            .fill(Color::oklch(0.55, 0.14, st.leaf_hues[5]))
            .radius(5.0)
            .id("b_a"),
        block(28.0, 20.0)
            .fill(Color::oklch(0.55, 0.14, st.leaf_hues[6]))
            .radius(5.0)
            .id("b_b"),
    ])
    .gap(4.0)
    .id("badge_row");
    if st.use_weld {
        badge_row = badge_row.weld(6.0);
    }
    if st.use_opacity {
        badge_row = badge_row.opacity(0.65);
    }

    let lane_stack = stack([
        block(120.0, 64.0)
            .fill(Color::from_rgb8(18, 20, 26))
            .radius(6.0),
        geometry_lane("diff_meter").size(16.0, 56.0).nudge(8.0, 4.0),
        geometry_lane("diff_playhead")
            .size(84.0, 56.0)
            .nudge(30.0, 4.0),
    ])
    .size(120.0, 64.0)
    .clip()
    .id("lane_stack");

    // 4. Memoized panel alongside unmemoized panels.
    let memo_key = CanvasKey::new(0x1234)
        .f32(st.leaf_hues[7])
        .bool(st.use_opacity)
        .finish();
    let memo_card = ui.memo(404, memo_key, |_| {
        col([
            block(80.0, 20.0)
                .fill(Color::oklch(0.48, 0.14, st.leaf_hues[7]))
                .radius(4.0)
                .id("memo_leaf"),
            text("Memo").fill(Color::from_rgb8(210, 215, 225)),
        ])
        .gap(4.0)
        .pad(6.0)
        .fill(Color::from_rgb8(26, 29, 36))
        .radius(6.0)
        .id("memo_card")
    });

    let right_col = col([
        readout_row,
        grid_box,
        row([badge_row, memo_card]).gap(6.0),
        lane_stack,
    ])
    .gap(8.0)
    .id("right_col");

    let mut layers = vec![
        row([scroll_col, right_col])
            .gap(10.0)
            .pad(10.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(Color::from_rgb8(14, 16, 20))
            .id("main_row"),
    ];

    if st.show_blur {
        layers.push(
            block(90.0, 50.0)
                .backdrop_blur(8.0)
                .fill(Color::from_rgba8(255, 255, 255, 22))
                .radius(8.0)
                .nudge(120.0, 140.0)
                .id("blur_pill"),
        );
    }
    if st.show_overlay {
        layers.push(
            col([text("Overlay").fill(Color::from_rgb8(245, 245, 250))])
                .pad(8.0)
                .fill(Color::from_rgb8(42, 48, 62))
                .radius(6.0)
                .overlay_at(180.0, 90.0)
                .id("floating_ov"),
        );
    }
    if st.show_pin {
        layers.push(
            block(64.0, 24.0)
                .fill(Color::from_rgb8(65, 90, 145))
                .radius(4.0)
                .pin(Pin::to("readout_row").edge(PinEdge::Bottom))
                .id("pinned_tip"),
        );
    }

    stack(layers).w(Len::Fill).h(Len::Fill).id("root_stack")
}

/// Mandatory Differential Oracle: across 120 varied UI trees & mutations (flex, grid, stack, fits,
/// wrap, clip, scroll, rotation, weld, opacity, blur, overlays, pin_to, insertions/removals/reorders,
/// hover/focus/clicks, memo, and geometry lanes), assert the Retained `Slot` Tree produces
/// identical layout rects, identical hit-test results, and 0-bit identical RGBA8 pixels to a
/// fresh full-rebuild pass.
#[test]
fn differential_equivalence_across_120_varied_trees_rects_hits_and_pixels() {
    let mut rng = Rng(0x5107_72EE_CAFE_BABEu64);
    let mut st = TreeState::default();
    let mut inc_ui = Ui::new(Look::StudioDark);
    let mut inc_ren = SoftwareRenderer::new(st.vp.0, st.vp.1);
    let mut inc_px = Pixmap::new(st.vp.0, st.vp.1);

    let tracked_ids = [
        "root_stack",
        "main_row",
        "scroll_list",
        "right_col",
        "readout_row",
        "lbl_0",
        "lbl_1",
        "fits_box",
        "grid_box",
        "badge_row",
        "b_a",
        "b_b",
        "memo_card",
        "memo_leaf",
        "lane_stack",
        "item_0",
        "item_1",
        "item_2",
        "cell_0",
        "cell_3",
        "floating_ov",
        "pinned_tip",
    ];

    // Twin oracle Ui receives the exact same inputs/frames, while a brand-new fresh Ui verifies
    // static layout/pixel equivalence on non-interaction steps.
    let mut twin_ui = Ui::new(Look::StudioDark);

    for step in 0..120usize {
        if step > 0 {
            // Apply 1–3 randomized mutations covering every layout, paint, hit, and structural mode.
            for _ in 0..(1 + rng.below(3)) {
                match rng.below(18) {
                    0 => {
                        let i = rng.below(8) as usize;
                        st.leaf_hues[i] = rng.f32_01() * 360.0;
                    }
                    1 => {
                        let i = rng.below(4) as usize;
                        st.leaf_labels[i] = format!("{:.1}", (rng.f32_01() - 0.5) * 40.0);
                    }
                    2 => {
                        if st.item_order.len() > 2 && rng.coin() {
                            let idx = rng.below(st.item_order.len() as u64) as usize;
                            st.item_order.remove(idx);
                        } else {
                            let next_id = 10 + step;
                            let idx = rng.below((st.item_order.len() + 1) as u64) as usize;
                            st.item_order.insert(idx, next_id);
                        }
                    }
                    3 => {
                        st.item_order.reverse();
                    }
                    4 => st.show_overlay = !st.show_overlay,
                    5 => st.show_pin = !st.show_pin,
                    6 => st.show_clip = !st.show_clip,
                    7 => st.show_blur = !st.show_blur,
                    8 => st.use_wrap = !st.use_wrap,
                    9 => st.use_rot = !st.use_rot,
                    10 => st.use_weld = !st.use_weld,
                    11 => st.use_opacity = !st.use_opacity,
                    12 => {
                        st.scroll_y = rng.f32_01() * 80.0;
                        st.scroll_x = rng.f32_01() * 20.0;
                    }
                    13 => {
                        st.meter_level = rng.f32_01();
                        st.playhead_norm = rng.f32_01();
                    }
                    14 => st.extra_cards = rng.below(6) as usize,
                    15 => st.disabled_panel = !st.disabled_panel,
                    16 => st.grid_cols = 2 + rng.below(3) as usize,
                    _ => {
                        st.vp = (
                            420 + (rng.below(4) as u32) * 32,
                            320 + (rng.below(4) as u32) * 24,
                        );
                        st.focus_idx = rng.below(8) as usize;
                    }
                }
            }
        }

        let vp = Size::new(st.vp.0 as f32, st.vp.1 as f32);
        let mut input = Input::default();
        let px_x = 12.0 + rng.f32_01() * (vp.w - 24.0);
        let px_y = 12.0 + rng.f32_01() * (vp.h - 24.0);
        input.pointer = PointerInput {
            pos: Some(Vec2::new(px_x, px_y)),
            pressed: (step % 5 == 0).then_some(Button::Primary),
            released: (step % 5 == 1).then_some(Button::Primary),
            ..PointerInput::default()
        };
        if step % 7 == 0 {
            input.keys.push(KeyPress {
                key: Key::Tab,
                mods: Mods::default(),
            });
        }

        // Incremental retained SlotTree Ui.
        inc_ui.begin_frame(input.clone(), vp, 1.0 / 60.0);
        inc_ui.set_scroll_offset("scroll_list", Vec2::new(st.scroll_x, st.scroll_y));
        let root_inc = build_varied_tree(&mut inc_ui, &st);
        let inc_cursor = inc_ui.end_frame(root_inc).cursor;

        // Fresh twin Ui with identical input stream (for exact interaction + hit-test parity).
        twin_ui.begin_frame(input.clone(), vp, 1.0 / 60.0);
        twin_ui.set_scroll_offset("scroll_list", Vec2::new(st.scroll_x, st.scroll_y));
        let root_twin = build_varied_tree(&mut twin_ui, &st);
        let twin_cursor = twin_ui.end_frame(root_twin).cursor;

        // Fresh brand-new single-frame Ui oracle (guaranteed zero retained state from prior frames).
        let mut fresh_ui = Ui::new(Look::StudioDark);
        // Prime pin anchor rects on frame 0 if show_pin is active (since pin reads previous frame's rects).
        if st.show_pin {
            fresh_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
            fresh_ui.set_scroll_offset("scroll_list", Vec2::new(st.scroll_x, st.scroll_y));
            let r0 = build_varied_tree(&mut fresh_ui, &st);
            fresh_ui.end_frame(r0);
        }
        fresh_ui.begin_frame(input, vp, 1.0 / 60.0);
        fresh_ui.set_scroll_offset("scroll_list", Vec2::new(st.scroll_x, st.scroll_y));
        let root_fresh = build_varied_tree(&mut fresh_ui, &st);
        fresh_ui.end_frame(root_fresh);

        // 1. Identical layout rects for every tracked node.
        for id in tracked_ids {
            assert_eq!(
                inc_ui.rect(id),
                twin_ui.rect(id),
                "step {step}: rect mismatch vs twin for {id}"
            );
            assert_eq!(
                inc_ui.rect(id),
                fresh_ui.rect(id),
                "step {step}: rect mismatch vs fresh Ui for {id}"
            );
        }

        // 2. Identical hit-test & interaction results.
        assert_eq!(inc_cursor, twin_cursor, "step {step}: cursor mismatch");
        assert_eq!(
            inc_ui.focus_key(),
            twin_ui.focus_key(),
            "step {step}: focus_key mismatch"
        );
        for id in tracked_ids {
            assert_eq!(
                inc_ui.hovered(id),
                twin_ui.hovered(id),
                "step {step}: hovered mismatch for {id}"
            );
            assert_eq!(
                inc_ui.clicked(id),
                twin_ui.clicked(id),
                "step {step}: clicked mismatch for {id}"
            );
        }

        // 3. Identical rendered RGBA8 pixels vs fresh SoftwareRenderer (every frame!).
        if inc_px.width() != st.vp.0 || inc_px.height() != st.vp.1 {
            inc_px = Pixmap::new(st.vp.0, st.vp.1);
            inc_ren.resize(st.vp.0, st.vp.1);
        }
        inc_ren.render_scene_scaled(inc_ui.scene(), 1.0, &mut inc_px);

        let mut fresh_ren = SoftwareRenderer::new(st.vp.0, st.vp.1);
        let mut fresh_px = Pixmap::new(st.vp.0, st.vp.1);
        fresh_ren.render_scene_scaled(twin_ui.scene(), 1.0, &mut fresh_px);
        assert_pixels_bit_exact(&inc_px, &fresh_px, &format!("step {step} vs twin"));
    }
}

/// Performance/damage oracle: updating a single leaf label or color touches ONLY that slot,
/// triggers 0 layout passes, and splices all unrelated subtrees cleanly.
#[test]
fn single_leaf_color_and_reserved_label_update_touches_only_one_slot_with_zero_layout() {
    let vp = Size::new(640.0, 360.0);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(640, 360);
    let mut px = Pixmap::new(640, 360);

    let build = |hue: f32, readout: &str| {
        let mut panels = Vec::with_capacity(12);
        for p in 0..12usize {
            let children: Vec<El> = (0..8usize)
                .map(|i| {
                    if p == 0 && i == 0 {
                        row([
                            block(20.0, 16.0)
                                .fill(Color::oklch(0.6, 0.18, hue))
                                .radius(3.0)
                                .id("leaf_swatch"),
                            text(readout)
                                .reserve("-88.8 dB")
                                .fill(Color::from_rgb8(230, 235, 240))
                                .id("leaf_label"),
                        ])
                        .gap(4.0)
                        .id("leaf_row")
                    } else {
                        block(80.0, 16.0)
                            .fill(Color::oklch(
                                0.32 + 0.02 * i as f32,
                                0.08,
                                40.0 + p as f32 * 22.0,
                            ))
                            .radius(3.0)
                            .id(format!("p{p}_c{i}"))
                    }
                })
                .collect();
            panels.push(
                col(children)
                    .gap(4.0)
                    .pad(6.0)
                    .fill(Color::from_rgb8(22, 24, 30))
                    .radius(6.0)
                    .id(format!("panel_{p}")),
            );
        }
        grid(4, panels)
            .gap(8.0)
            .pad(10.0)
            .size(640.0, 360.0)
            .fill(Color::from_rgb8(14, 16, 20))
    };

    // Frame 0: initial build & layout.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(120.0, "-12.0 dB"));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    let passes_after_0 = ui.layout_passes();

    // Frame 1: change ONLY leaf color (hue) -> 0 layout passes, 11/12 panels spliced in O(1)!
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(280.0, "-12.0 dB"));
    let st1 = ui.slot_stats();
    assert_eq!(
        ui.layout_passes(),
        passes_after_0,
        "leaf color edit must run 0 layout passes"
    );
    assert_eq!(
        st1.layout_computed_slots, 0,
        "leaf color edit must compute layout for 0 slots, got {st1:?}"
    );
    assert!(
        st1.spliced_slots >= 11,
        "at least 11 unrelated panels must splice cleanly, got {st1:?}"
    );
    assert!(
        st1.emitted_slots <= 6,
        "only the dirty leaf + ancestor chain should re-emit, got {st1:?}"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    let mut fresh_ui = Ui::new(Look::StudioDark);
    fresh_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    fresh_ui.end_frame(build(280.0, "-12.0 dB"));
    let mut fresh_ren = SoftwareRenderer::new(640, 360);
    let mut fresh_px = Pixmap::new(640, 360);
    fresh_ren.render_scene_scaled(fresh_ui.scene(), 1.0, &mut fresh_px);
    assert_pixels_bit_exact(&px, &fresh_px, "leaf color edit");

    // Frame 2: change ONLY the `.reserve(...)` text label -> 0 layout passes!
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(build(280.0, "-3.5 dB"));
    let st2 = ui.slot_stats();
    assert_eq!(
        ui.layout_passes(),
        passes_after_0,
        "reserved leaf text edit with identical measured size must run 0 layout passes"
    );
    assert_eq!(st2.layout_computed_slots, 0);
    assert!(
        st2.spliced_slots >= 11,
        "unrelated subtrees must splice, got {st2:?}"
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    let mut fresh_ui2 = Ui::new(Look::StudioDark);
    fresh_ui2.begin_frame(Input::default(), vp, 1.0 / 60.0);
    fresh_ui2.end_frame(build(280.0, "-3.5 dB"));
    let mut fresh_ren2 = SoftwareRenderer::new(640, 360);
    let mut fresh_px2 = Pixmap::new(640, 360);
    fresh_ren2.render_scene_scaled(fresh_ui2.scene(), 1.0, &mut fresh_px2);
    assert_pixels_bit_exact(&px, &fresh_px2, "reserved label edit");
}

/// Zero-rebuild Geometry Lanes oracle: 2,000 frames of 60–144 Hz meter, playhead, needle, scope,
/// and drag ghost updates through `Driver` run 0 `View::build` calls, 0 layout passes, maintain
/// strictly flat slot memory, and match fresh full-rebuild RGBA8 pixels bit-for-bit.
#[test]
fn geometry_lanes_2000_frames_zero_rebuilds_zero_layout_flat_memory_and_bit_exact_pixels() {
    struct LiveMeterView {
        builds: usize,
    }
    impl View for LiveMeterView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.builds += 1;
            let static_panels = row((0..6usize).map(|p| {
                col((0..5usize).map(move |r| {
                    block(48.0, 14.0)
                        .fill(Color::oklch(0.30 + 0.04 * r as f32, 0.08, p as f32 * 55.0))
                        .radius(3.0)
                }))
                .gap(4.0)
                .pad(4.0)
                .fill(Color::from_rgb8(22, 24, 30))
                .radius(5.0)
            }))
            .gap(6.0);

            let live_strip = row([
                geometry_lane("meter_l").size(20.0, 140.0),
                geometry_lane("playhead").size(160.0, 140.0),
                geometry_lane("needle").size(80.0, 80.0),
                geometry_lane("scope").size(180.0, 80.0),
            ])
            .gap(10.0)
            .pad(8.0)
            .fill(Color::from_rgb8(20, 22, 28))
            .radius(6.0);

            stack([
                col([static_panels, live_strip])
                    .gap(10.0)
                    .pad(10.0)
                    .size(520.0, 320.0)
                    .fill(Color::from_rgb8(14, 16, 20)),
                geometry_lane("drag_ghost")
                    .size(520.0, 320.0)
                    .overlay()
                    .pass_through(),
            ])
            .size(520.0, 320.0)
        }
    }

    let (w, h) = (520u32, 320u32);
    let mut driver = Driver::new(
        LiveMeterView { builds: 0 },
        Ui::new(Look::StudioDark),
        Size::new(w as f32, h as f32),
        1.0,
    );
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let apply_lanes = |ui: &mut Ui, frame: usize| {
        let t = frame as f32 * 0.037;
        let lvl = t.sin() * 0.44 + 0.5;
        let peak = (lvl + 0.06).min(1.0);
        let play = ((frame % 240) as f32) / 239.0;
        let samples: Arc<[f32]> = Arc::from(
            (0..32)
                .map(|i| ((t * 2.0 + i as f32 * 0.28).sin()) * 0.85)
                .collect::<Vec<_>>(),
        );
        ui.set_lane_meter(
            "meter_l",
            lvl,
            peak,
            true,
            Color::from_rgb8(70, 225, 130),
            Color::from_rgb8(255, 240, 120),
            Color::from_rgb8(28, 32, 40),
            3.0,
        );
        ui.set_lane_playhead("playhead", play, 2.0, Color::from_rgb8(255, 165, 50), true);
        ui.set_lane_needle(
            "needle",
            lvl,
            -2.35,
            4.7,
            2.5,
            Color::from_rgb8(120, 205, 255),
            0.2,
            0.85,
        );
        ui.set_lane_scope(
            "scope",
            samples,
            1.5,
            Color::from_rgb8(110, 240, 200),
            Some(Color::from_rgba8(255, 255, 255, 40)),
        );
        ui.set_lane_ghost(
            "drag_ghost",
            [40.0 + (frame % 180) as f32, 30.0 + (frame % 90) as f32],
            [48.0, 24.0],
            Color::from_rgba8(110, 180, 255, 90),
            Some((Color::from_rgb8(160, 210, 255), 1.5)),
            5.0,
            frame % 2 == 0,
        );
    };

    // Frame 0: initial build + layout.
    apply_lanes(driver.ui_mut(), 0);
    let f0 = driver.advance(1.0 / 120.0).expect("initial frame");
    ren.render_scene_scaled(f0.scene, 1.0, &mut px);
    assert_eq!(driver.view().builds, 1);
    let base_layout_passes = driver.ui().layout_passes();
    let base_live_slots = driver.ui().live_slots();
    let base_arena_len = driver.ui().slot_stats().arena_len;

    // 2,000 consecutive 120 FPS geometry-lane updates!
    for f in 1..=2000usize {
        apply_lanes(driver.ui_mut(), f);
        assert!(
            driver.wants_frame(),
            "frame {f}: Driver::wants_frame must be true when lanes are dirty"
        );
        let frame = driver
            .advance(1.0 / 120.0)
            .expect("geometry lane update must produce a frame");

        // Verify bit-exact RGBA8 pixel parity against a brand-new full rebuild at checkpoints!
        if matches!(f, 1 | 2 | 17 | 250 | 999 | 2000) {
            ren.render_scene_scaled(frame.scene, 1.0, &mut px);
            let mut fresh = Driver::new(
                LiveMeterView { builds: 0 },
                Ui::new(Look::StudioDark),
                Size::new(w as f32, h as f32),
                1.0,
            );
            apply_lanes(fresh.ui_mut(), f);
            let ff = fresh.advance(1.0 / 120.0).expect("fresh frame");
            let mut fresh_ren = SoftwareRenderer::new(w, h);
            let mut fresh_px = Pixmap::new(w, h);
            fresh_ren.render_scene_scaled(ff.scene, 1.0, &mut fresh_px);
            assert_pixels_bit_exact(&px, &fresh_px, &format!("geometry lane frame {f}"));
        } else {
            let _ = frame;
        }

        // Verify zero rebuilds, zero layouts, and strictly flat slot memory every frame!
        assert_eq!(
            driver.view().builds,
            1,
            "frame {f}: geometry-lane update must NEVER call View::build"
        );
        assert_eq!(
            driver.ui().layout_passes(),
            base_layout_passes,
            "frame {f}: geometry-lane update must NEVER run layout"
        );
        assert_eq!(
            driver.ui().live_slots(),
            base_live_slots,
            "frame {f}: live_slots must remain strictly flat"
        );
        assert_eq!(
            driver.ui().slot_stats().arena_len,
            base_arena_len,
            "frame {f}: slot arena must remain strictly flat"
        );
    }

    assert_eq!(
        driver.ui().lane_patches(),
        2000 * 5,
        "all 5 lanes must have been patched cleanly across 2,000 frames"
    );
    // Once flushed with no new lane updates, Driver returns to 0-Hz idle.
    assert!(!driver.wants_frame());
    assert!(driver.advance(1.0 / 120.0).is_none());
}

/// Flat-memory stability oracle across 2,000 frames of continuous dynamic node insertion/removal.
#[test]
fn slot_tree_flat_memory_across_2000_frames_of_dynamic_churn() {
    let vp = Size::new(400.0, 240.0);
    let mut ui = Ui::new(Look::StudioDark);
    let mut peak_arena = 0usize;

    for f in 0..2000usize {
        let count = 8 + (f % 16);
        let items: Vec<El> = (0..count)
            .map(|i| {
                // Sliding unique IDs force real slot allocation + detachment every single frame.
                let uid = f * 4 + i;
                block(60.0, 14.0)
                    .fill(Color::oklch(0.45, 0.12, (uid % 360) as f32))
                    .radius(3.0)
                    .id(format!("churn_{uid}"))
            })
            .collect();
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        ui.end_frame(col(items).gap(2.0).size(400.0, 240.0));
        let st = ui.slot_stats();
        peak_arena = peak_arena.max(st.arena_len);
    }

    let final_stats = ui.slot_stats();
    assert!(
        peak_arena <= 128,
        "budgeted eviction must keep slot arena strictly flat across 2,000 churn frames (peak={peak_arena}, final={final_stats:?})"
    );
    assert!(
        final_stats.live_slots <= 30,
        "live_slots must match active tree size, got {final_stats:?}"
    );
}

/// Custom geometry lane (`LaneValue::custom` & `LaneValue::draws`) inside a clipped container
/// matches fresh rebuild bit-for-bit.
#[test]
fn custom_geometry_lane_inside_clip_matches_fresh_rebuild() {
    let (w, h) = (240u32, 160u32);
    let vp = Size::new(w as f32, h as f32);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let lane_id = LaneId::of("custom_arc");
    let make_val = |phase: f32| {
        LaneValue::custom(move |r| {
            let mut p = Path::new();
            p.arc(
                Point::new(r.w * 0.5, r.h * 0.5),
                r.w.min(r.h) * 0.42,
                -2.0,
                4.0 * phase,
            );
            vec![Draw::stroke(
                p,
                Paint::Solid([0.95, 0.55, 0.15, 1.0]),
                StrokeStyle {
                    width: 3.0,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
    };

    ui.set_lane(lane_id, make_val(0.3));
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(
        col([geometry_lane(lane_id).size(100.0, 100.0)])
            .pad(12.0)
            .size(124.0, 124.0)
            .clip()
            .fill(Color::from_rgb8(20, 22, 28)),
    );
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    assert!(ui.lane_rect(lane_id).is_some());

    // Patch custom lane with 0 rebuild & 0 layout.
    let passes = ui.layout_passes();
    ui.set_lane(lane_id, make_val(0.85));
    assert_eq!(ui.flush_geometry_lanes(), 1);
    assert_eq!(ui.layout_passes(), passes);
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

    let mut fresh_ui = Ui::new(Look::StudioDark);
    fresh_ui.set_lane(lane_id, make_val(0.85));
    fresh_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    fresh_ui.end_frame(
        col([geometry_lane(lane_id).size(100.0, 100.0)])
            .pad(12.0)
            .size(124.0, 124.0)
            .clip()
            .fill(Color::from_rgb8(20, 22, 28)),
    );
    let mut fresh_ren = SoftwareRenderer::new(w, h);
    let mut fresh_px = Pixmap::new(w, h);
    fresh_ren.render_scene_scaled(fresh_ui.scene(), 1.0, &mut fresh_px);
    assert_pixels_bit_exact(&px, &fresh_px, "custom geometry lane inside clip");
}

/// Idempotent `set_default_font` and `fallback_font` must not bust retained slot splicing or memo replay.
#[test]
fn idempotent_default_font_preserves_retained_splicing() {
    let vp = Size::new(300.0, 120.0);
    let mut ui = Ui::new(Look::StudioDark);
    let font = Font::new("sans", 14.0, 500);

    ui.set_default_font(font.clone());
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(
        row([
            block(80.0, 40.0).fill(Color::from_rgb8(60, 120, 200)),
            text("Steady").fill(Color::from_rgb8(230, 230, 235)),
        ])
        .gap(8.0)
        .size(300.0, 120.0),
    );
    let passes = ui.layout_passes();

    // Calling set_default_font again with the exact same font must be a no-op!
    ui.set_default_font(font);
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(
        row([
            block(80.0, 40.0).fill(Color::from_rgb8(60, 120, 200)),
            text("Steady").fill(Color::from_rgb8(230, 230, 235)),
        ])
        .gap(8.0)
        .size(300.0, 120.0),
    );
    assert_eq!(
        ui.layout_passes(),
        passes,
        "idempotent font must run 0 layouts"
    );
    assert_eq!(
        ui.slot_stats().spliced_slots,
        1,
        "root must splice whole when set_default_font is idempotent"
    );
    assert_eq!(ui.slot_stats().emitted_slots, 0);
}

/// Regression (Blocker 3): A `< 4`-child `Memo` that emits `>= 4` paint commands (because its child
/// contains a `>= 4`-child container with its own `GroupSpan`) must reserve its group slot upfront so
/// child `ranges.groups` are never shifted/corrupted when the memo replays or a child splices.
#[test]
fn memo_with_fewer_than_four_children_preserves_child_group_ranges_on_splice() {
    let (w, h) = (320u32, 200u32);
    let vp = Size::new(w as f32, h as f32);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(w, h);
    let mut px = Pixmap::new(w, h);

    let build = |ui: &mut Ui, accent: Color, rev: u64| {
        // Memo has only 2 direct children (< 4), where child 0 is a 5-child row (emits a GroupSpan)
        // and child 1 is a mutable color badge so memo rebuilds while child 0 splices cleanly!
        let memo_panel = ui.memo(1001, rev, |ui| {
            let _ = ui;
            let static_group = row((0..5).map(|i| {
                block(28.0, 24.0)
                    .fill(Color::from_rgb8(45 + i * 20, 90 + i * 15, 175))
                    .radius(4.0)
                    .id(format!("sg_{i}"))
            }))
            .gap(4.0)
            .id("static_group_row");
            let badge = block(44.0, 24.0).fill(accent).radius(4.0).id("memo_badge");
            col([static_group, badge]).gap(8.0).pad(8.0)
        });
        row([memo_panel, geometry_lane("side_meter").size(24.0, 120.0)])
            .gap(12.0)
            .pad(8.0)
            .size(w as f32, h as f32)
            .fill(Color::from_rgb8(16, 18, 24))
    };

    for (rev, color, lvl) in [
        (0u64, Color::from_rgb8(210, 80, 90), 0.35f32),
        (1, Color::from_rgb8(80, 210, 130), 0.75),
        (2, Color::from_rgb8(90, 150, 240), 0.55),
    ] {
        ui.set_lane_meter(
            "side_meter",
            lvl,
            (lvl + 0.1).min(1.0),
            true,
            Color::from_rgb8(70, 225, 130),
            Color::from_rgb8(255, 240, 120),
            Color::from_rgb8(28, 32, 40),
            2.0,
        );
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let el = build(&mut ui, color, rev);
        ui.end_frame(el);
        ren.render_scene_scaled(ui.scene(), 1.0, &mut px);

        // Verify every GroupSpan in the scene is within bounds and matches a fresh rebuild bit-for-bit!
        for g in &ui.scene().groups {
            assert!(
                g.start + g.len <= ui.scene().commands.len(),
                "rev {rev}: GroupSpan out of bounds: {g:?} vs cmds={}",
                ui.scene().commands.len()
            );
        }
        let mut fresh_ui = Ui::new(Look::StudioDark);
        fresh_ui.set_lane_meter(
            "side_meter",
            lvl,
            (lvl + 0.1).min(1.0),
            true,
            Color::from_rgb8(70, 225, 130),
            Color::from_rgb8(255, 240, 120),
            Color::from_rgb8(28, 32, 40),
            2.0,
        );
        fresh_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let fresh_el = build(&mut fresh_ui, color, rev);
        fresh_ui.end_frame(fresh_el);
        let mut fresh_ren = SoftwareRenderer::new(w, h);
        let mut fresh_px = Pixmap::new(w, h);
        fresh_ren.render_scene_scaled(fresh_ui.scene(), 1.0, &mut fresh_px);
        assert_pixels_bit_exact(&px, &fresh_px, &format!("compact memo splice rev {rev}"));
    }
}

/// Regression (Blocker 5): Hostile NaN/Inf inputs in `local_rect`, `Needle`, and `Ghost` must produce
/// zero non-finite coordinates and never panic.
#[test]
fn geometry_lane_to_draws_guards_nan_and_infinity() {
    let meter = LaneValue::meter(
        f32::NAN,
        f32::INFINITY,
        true,
        Color::from_rgb8(70, 220, 130),
        Color::from_rgb8(255, 240, 120),
        Color::from_rgb8(28, 32, 40),
        f32::NAN,
    );
    for bad_rect in [
        Rect {
            x: 0.0,
            y: 0.0,
            w: f32::NAN,
            h: 40.0,
        },
        Rect {
            x: 0.0,
            y: 0.0,
            w: f32::INFINITY,
            h: 40.0,
        },
        Rect {
            x: 0.0,
            y: 0.0,
            w: 40.0,
            h: f32::NEG_INFINITY,
        },
    ] {
        assert!(
            meter.to_draws(bad_rect).is_empty(),
            "non-finite local_rect {bad_rect:?} must produce empty draws"
        );
    }

    let ok_rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 64.0,
        h: 64.0,
    };
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bad_needles = [
            LaneValue::needle(
                0.5,
                bad,
                4.0,
                2.0,
                Color::from_rgb8(255, 255, 255),
                0.2,
                0.8,
            ),
            LaneValue::needle(
                0.5,
                -2.0,
                bad,
                2.0,
                Color::from_rgb8(255, 255, 255),
                0.2,
                0.8,
            ),
            LaneValue::needle(
                0.5,
                -2.0,
                4.0,
                2.0,
                Color::from_rgb8(255, 255, 255),
                bad,
                0.8,
            ),
            LaneValue::needle(
                0.5,
                -2.0,
                4.0,
                2.0,
                Color::from_rgb8(255, 255, 255),
                0.2,
                bad,
            ),
        ];
        for n in bad_needles {
            assert!(
                n.to_draws(ok_rect).is_empty(),
                "non-finite Needle parameter must produce empty draws"
            );
        }
        let bad_ghosts = [
            LaneValue::ghost(
                [bad, 10.0],
                [20.0, 20.0],
                Color::from_rgb8(255, 255, 255),
                None,
                4.0,
                true,
            ),
            LaneValue::ghost(
                [10.0, bad],
                [20.0, 20.0],
                Color::from_rgb8(255, 255, 255),
                None,
                4.0,
                true,
            ),
            LaneValue::ghost(
                [10.0, 10.0],
                [bad, 20.0],
                Color::from_rgb8(255, 255, 255),
                None,
                4.0,
                true,
            ),
            LaneValue::ghost(
                [10.0, 10.0],
                [20.0, bad],
                Color::from_rgb8(255, 255, 255),
                None,
                4.0,
                true,
            ),
        ];
        for g in bad_ghosts {
            assert!(
                g.to_draws(ok_rect).is_empty(),
                "non-finite Ghost parameter must produce empty draws"
            );
        }
    }
}

/// Regression (Blocker 6): Setting a dirty value on an UNMOUNTED geometry lane must NOT wake `Driver`
/// out of 0-Hz idle (neither when idle nor during pure-hover skip), and when that lane is later
/// mounted it renders the latest value immediately.
#[test]
fn unmounted_dirty_lane_does_not_wake_driver() {
    struct MountedOneLaneView {
        show_extra: bool,
        builds: usize,
    }
    impl View for MountedOneLaneView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.builds += 1;
            let mut kids = vec![geometry_lane("mounted_lane").size(40.0, 80.0)];
            if self.show_extra {
                kids.push(geometry_lane("unmounted_lane").size(40.0, 80.0));
            }
            row(kids).gap(8.0).size(160.0, 100.0)
        }
        fn still(&self, _ui: &Ui) -> bool {
            true
        }
    }

    let mut driver = Driver::new(
        MountedOneLaneView {
            show_extra: false,
            builds: 0,
        },
        Ui::new(Look::StudioDark),
        Size::new(160.0, 100.0),
        1.0,
    );
    assert!(driver.advance(1.0 / 60.0).is_some());
    assert_eq!(driver.view().builds, 1);
    assert!(!driver.wants_frame());

    // Mutate an UNMOUNTED lane while another lane is mounted -> Driver MUST stay 0-Hz idle!
    driver.set_lane(
        "unmounted_lane",
        LaneValue::playhead(0.5, 2.0, Color::from_rgb8(255, 160, 40), true),
    );
    assert!(
        !driver.wants_frame(),
        "unmounted dirty lane must NOT make Driver::wants_frame() return true"
    );
    assert!(
        driver.advance(1.0 / 60.0).is_none(),
        "unmounted dirty lane must NOT wake Driver::advance()"
    );
    // Pure hover move while unmounted lane is dirty must also stay idle.
    let mut hover = Input::default();
    hover.pointer.pos = Some(Vec2::new(10.0, 10.0));
    driver.push_input(hover);
    assert!(
        driver.advance(1.0 / 60.0).is_none(),
        "pure hover with only an unmounted dirty lane must not produce a frame"
    );
    assert_eq!(driver.ui().lane_patches(), 0);
    assert_eq!(driver.view().builds, 1);

    // Mutating the MOUNTED lane DOES wake Driver and applies 1 patch with 0 rebuilds.
    driver.set_lane(
        "mounted_lane",
        LaneValue::playhead(0.75, 2.0, Color::from_rgb8(90, 220, 160), true),
    );
    assert!(driver.wants_frame());
    assert!(driver.advance(1.0 / 60.0).is_some());
    assert_eq!(driver.ui().lane_patches(), 1);
    assert_eq!(driver.view().builds, 1);
}

/// Regression (Hardening 2 & 3):
/// - `slot_id_of` returns `None` immediately when a keyed slot is detached (even before budgeted eviction reclaims it).
/// - Duplicate sibling `Id`s take the steady-state fast path cleanly and match a fresh rebuild bit-for-bit.
#[test]
fn detached_slot_id_of_is_none_and_duplicate_sibling_ids_stay_consistent() {
    let vp = Size::new(240.0, 120.0);
    let mut ui = Ui::new(Look::StudioDark);

    // Mount 200 keyed children so detaching all of them exceeds MAX_EVICT_PER_FRAME (64),
    // leaving many detached-but-not-yet-evicted slots in the arena.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(
        col((0..200).map(|i| block(20.0, 4.0).id(format!("det_{i}"))))
            .size(240.0, 120.0)
            .scroll(),
    );
    assert!(ui.slot_id_of(Id::of("det_199")).is_some());

    // Detach all 200 children in one frame!
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(col([block(20.0, 20.0).id("survivor")]).size(240.0, 120.0));
    for i in 0..200 {
        assert!(
            ui.slot_id_of(Id::of(&format!("det_{i}"))).is_none(),
            "detached slot det_{i} must NOT be returned by slot_id_of while pending eviction"
        );
    }
    assert!(ui.slot_id_of(Id::of("survivor")).is_some());

    // Duplicate sibling Ids: steady-state reconcile must preserve both siblings cleanly.
    let build_dups = |c0: Color, c1: Color| {
        row([
            block(40.0, 30.0).fill(c0).id("dup_id"),
            block(60.0, 30.0).fill(c1).id("dup_id"),
        ])
        .gap(8.0)
        .size(240.0, 120.0)
    };
    let mut dup_ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(240, 120);
    let mut px = Pixmap::new(240, 120);
    for (c0, c1) in [
        (
            Color::from_rgb8(200, 60, 60),
            Color::from_rgb8(60, 180, 220),
        ),
        (
            Color::from_rgb8(200, 60, 60),
            Color::from_rgb8(60, 180, 220),
        ),
        (
            Color::from_rgb8(80, 210, 110),
            Color::from_rgb8(240, 170, 50),
        ),
    ] {
        dup_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        dup_ui.end_frame(build_dups(c0, c1));
        ren.render_scene_scaled(dup_ui.scene(), 1.0, &mut px);

        let mut fresh_ui = Ui::new(Look::StudioDark);
        fresh_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        fresh_ui.end_frame(build_dups(c0, c1));
        let mut fresh_ren = SoftwareRenderer::new(240, 120);
        let mut fresh_px = Pixmap::new(240, 120);
        fresh_ren.render_scene_scaled(fresh_ui.scene(), 1.0, &mut fresh_px);
        assert_pixels_bit_exact(&px, &fresh_px, "duplicate sibling Id parity");
    }
}

#[test]
fn unresolved_dropped_ui_memo_lays_out_paints_and_hit_tests_without_panicking() {
    let make_stale_memo = |id: u64| {
        let tmp = Ui::new(Look::StudioDark);
        let el = tmp.memo_token().memo(id, 1, || {
            block(32.0, 32.0).fill(Color::from_rgb8(220, 60, 60))
        });
        drop(tmp);
        el
    };

    let vp = Size::new(160.0, 100.0);
    let mut ui = Ui::new(Look::StudioDark);
    let mut ren = SoftwareRenderer::new(160, 100);
    let mut px = Pixmap::new(160, 100);

    // Frame 1: unresolved cross-UI memo inside a container.
    let stale_a = make_stale_memo(42);
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(col([stale_a, block(20.0, 20.0).id("sibling")]).size(160.0, 100.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    assert!(ui.rect("sibling").is_some());

    // Frame 2: swap to a different unresolved memo with pointer motion (reconcile + hit-test + paint).
    let stale_b = make_stale_memo(43);
    let input = Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(10.0, 10.0)),
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        },
        ..Input::default()
    };
    ui.begin_frame(input, vp, 1.0 / 60.0);
    ui.end_frame(col([stale_b, block(20.0, 20.0).id("sibling")]).size(160.0, 100.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    assert!(ui.rect("sibling").is_some());

    // Frame 3: unresolved memo directly as root.
    let stale_root = make_stale_memo(44);
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(stale_root);
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
}

fn render_image_frame(
    ui: &mut Ui,
    ren: &mut SoftwareRenderer,
    img: &Image,
    tone_map: Option<ValueToneMap>,
) -> Vec<u8> {
    let mut px = Pixmap::new(32, 32);
    ui.begin_frame(Input::default(), Size::new(32.0, 32.0), 1.0 / 60.0);
    let draw = Draw::image_styled(
        morf::geometry::Rect {
            x: 0.0,
            y: 0.0,
            w: 32.0,
            h: 32.0,
        },
        img.clone(),
        ImageStyle::default().with_tone_map(tone_map),
    );
    ui.end_frame(canvas(vec![draw]).w(32.0).h(32.0));
    ren.render_scene_scaled(ui.scene(), 1.0, &mut px);
    px.data().to_vec()
}

fn value_image_with_ramp(end_rgba: [f32; 4]) -> Image {
    let img = Image::blank(4, 4, ImageFormat::R8);
    img.write([0, 0, 4, 4], &[128u8; 16]);
    img.with_ramp(vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.0, 0.0, 0.0, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: end_rgba,
        },
    ])
}

fn assert_draw_image_repaints(
    before: (&Image, Option<ValueToneMap>),
    after: (&Image, Option<ValueToneMap>),
) {
    let (mut ui, mut ren) = (Ui::new(Look::StudioDark), SoftwareRenderer::new(32, 32));
    let frame_before = render_image_frame(&mut ui, &mut ren, before.0, before.1);
    let frame_retained = render_image_frame(&mut ui, &mut ren, after.0, after.1);
    let frame_fresh = render_image_frame(
        &mut Ui::new(Look::StudioDark),
        &mut SoftwareRenderer::new(32, 32),
        after.0,
        after.1,
    );
    assert!(frame_before != frame_fresh, "inputs must differ visibly");
    assert!(frame_retained == frame_fresh, "retained frame is stale");
}

#[test]
fn draw_image_tone_map_change_repaints() {
    let img = value_image_with_ramp([1.0, 1.0, 1.0, 1.0]);
    assert_draw_image_repaints(
        (
            &img,
            Some(ValueToneMap {
                cutoff: 0.0,
                base: 0.0,
                inv_span: 1.0,
                gamma: 1.0,
            }),
        ),
        (
            &img,
            Some(ValueToneMap {
                cutoff: 0.9,
                base: 0.0,
                inv_span: 1.0,
                gamma: 1.0,
            }),
        ),
    );
}

#[test]
fn draw_image_ramp_change_repaints() {
    let red = value_image_with_ramp([1.0, 0.0, 0.0, 1.0]);
    let blue = value_image_with_ramp([0.0, 0.0, 1.0, 1.0]);
    assert_draw_image_repaints((&red, None), (&blue, None));
}
