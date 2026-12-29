//! The command menu and the dock, driven through a real `Ui`.

use morf::geometry::Point;
use morf::prelude::{Align, El, Key, Ui, Vec2, block, col};
use morf::raw::Focus as _;
use morf_kit::testing::Host;
use morf_kit::{Tokens, activated};
use morf_kit_overlay::{
    DockPanel, Edge, MenuItem, action_menu, context_menu, dock, item, separator, splitter, submenu,
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Do {
    Copy,
    Paste,
    Snap,
    Low,
    High,
}

/// Rows: 0 copy, 1 paste (off), 2 rule, 3 snap, 4 export { 0 low, 1 high }.
fn items() -> [MenuItem<Do>; 5] {
    [
        item("Copy", Do::Copy).shortcut("Ctrl+C"),
        item("Paste", Do::Paste).disabled(true),
        separator(),
        item("Snap", Do::Snap).toggle(true),
        submenu("Export", [item("Low", Do::Low), item("High", Do::High)]),
    ]
}

/// Opens the menu, lets `drive` use it, and returns what it picked and whether it is still open.
fn run(drive: impl FnOnce(&mut Host, &mut dyn FnMut(&mut Ui) -> El)) -> (Vec<Do>, bool) {
    let t = Tokens::studio();
    let (mut open, mut picks) = (false, Vec::new());
    let mut build = |ui: &mut Ui| {
        if activated(ui, "edit") {
            open = !open;
        }
        let (menu, pick) = action_menu(ui, &t, "edit", &mut open, items());
        picks.extend(pick);
        let mut anchor = block(60.0, 20.0).focusable().id("edit");
        anchor.children.push(menu);
        col([anchor, block(10.0, 10.0).id("elsewhere")])
            .align(Align::Start)
            .gap(220.0)
            .pad(10.0)
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("edit");
    h.click(p, &mut build);
    h.go(p, &mut build);
    assert!(h.bench.ui.rect("edit:menu").is_some(), "it opened");
    drive(&mut h, &mut build);
    drop(build);
    (picks, open)
}

#[test]
fn a_click_picks_once_and_closes() {
    let (picks, open) = run(|h, b| {
        let p = h.centre("edit:3");
        h.click(p, b);
        h.go(p, b);
        assert!(h.bench.ui.rect("edit:menu").is_none());
    });
    assert_eq!((picks, open), (vec![Do::Snap], false));
}

#[test]
fn a_disabled_row_and_a_rule_do_nothing() {
    let (picks, open) = run(|h, b| {
        let p = h.centre("edit:1");
        h.click(p, b);
        h.go(p, b);
    });
    assert_eq!((picks, open), (vec![], true));
}

#[test]
fn the_keys_skip_what_cannot_be_picked_and_enter_a_submenu() {
    let (picks, _) = run(|h, b| {
        h.key(Key::Down, "", b);
        h.key(Key::Down, "", b);
        h.key(Key::Enter, "", b);
    });
    assert_eq!(picks, [Do::Snap], "over the disabled row and the rule");
    let (picks, _) = run(|h, b| {
        h.key(Key::Up, "", b);
        h.key(Key::Right, "", b);
        h.key(Key::Down, "", b);
        h.key(Key::Enter, "", b);
    });
    assert_eq!(picks, [Do::High]);
    let (picks, _) = run(|h, b| {
        h.key(Key::End, "", b);
        h.key(Key::Right, "", b);
        h.key(Key::Left, "", b);
        h.key(Key::Down, "", b);
        h.key(Key::Space, " ", b);
    });
    assert_eq!(picks, [Do::Copy], "back out, and round the end");
}

#[test]
fn escape_closes_one_menu_at_a_time_and_a_press_outside_closes_all() {
    let (picks, open) = run(|h, b| {
        h.key(Key::End, "", b);
        h.key(Key::Right, "", b);
        assert!(h.bench.ui.rect("edit:4:menu").is_some());
        h.key(Key::Escape, "", b);
        assert!(h.bench.ui.rect("edit:4:menu").is_none());
        assert!(h.bench.ui.rect("edit:menu").is_some());
        // The keys still reach it.
        h.key(Key::Right, "", b);
        assert!(h.bench.ui.rect("edit:4:menu").is_some());
        h.key(Key::Escape, "", b);
        h.key(Key::Escape, "", b);
        assert!(h.bench.ui.rect("edit:menu").is_none());
    });
    assert_eq!((picks, open), (vec![], false));
    let (picks, open) = run(|h, b| {
        h.key(Key::End, "", b);
        h.key(Key::Right, "", b);
        let p = h.centre("elsewhere");
        h.click(p, b);
        assert!(h.bench.ui.rect("edit:menu").is_none());
    });
    assert_eq!((picks, open), (vec![], false));
}

#[test]
fn a_submenu_follows_a_resting_pointer_and_survives_a_crossing_one() {
    let (picks, _) = run(|h, b| {
        let (export, snap) = (h.centre("edit:4"), h.centre("edit:3"));
        h.go(export, b);
        h.wait(0.5, b);
        let (row, sub) = (h.bench.rect("edit:4"), h.bench.rect("edit:4:menu"));
        assert!(
            sub.x >= row.x + row.w - 1.0,
            "beside its row: {sub:?} {row:?}"
        );
        h.go(snap, b);
        h.go(snap, b);
        assert!(h.bench.ui.rect("edit:4:menu").is_some(), "only passing");
        let high = h.centre("edit:4:1");
        h.click(high, b);
    });
    assert_eq!(picks, [Do::High]);
    run(|h, b| {
        let (export, snap) = (h.centre("edit:4"), h.centre("edit:3"));
        h.click(export, b);
        h.go(snap, b);
        h.wait(0.5, b);
        assert!(
            h.bench.ui.rect("edit:4:menu").is_none(),
            "it rested elsewhere"
        );
    });
}

#[test]
fn the_keyboard_goes_back_to_what_opened_the_menu() {
    let t = Tokens::studio();
    let mut open = false;
    let mut build = |ui: &mut Ui| {
        if activated(ui, "edit") {
            open = !open;
        }
        let (menu, _) = action_menu(ui, &t, "edit", &mut open, items());
        let mut anchor = block(60.0, 20.0).focusable().id("edit");
        anchor.children.push(menu);
        col([anchor]).pad(10.0)
    };
    let mut h = Host::new(&mut build);
    h.key(Key::Tab, "", &mut build);
    h.key(Key::Enter, "", &mut build);
    assert!(h.bench.ui.rect("edit:menu").is_some());
    h.key(Key::Down, "", &mut build);
    h.key(Key::Enter, "", &mut build);
    assert!(h.bench.ui.rect("edit:menu").is_none());
    assert_eq!(h.bench.ui.focus_key(), Some("edit"));
}

#[test]
fn opening_with_enter_keeps_selected_menu_open() {
    let t = Tokens::studio();
    let mut open = false;
    let picked = std::cell::Cell::new(None);
    let mut build = |ui: &mut Ui| {
        if activated(ui, "mode") {
            open = !open;
        }
        let choices = [item("LFO", "lfo").selected(true), item("Envelope", "env")];
        let (menu, chosen) = action_menu(ui, &t, "mode", &mut open, choices);
        if chosen.is_some() {
            picked.set(chosen);
        }
        let mut anchor = block(60.0, 20.0).focusable().id("mode");
        anchor.children.push(menu);
        col([anchor]).pad(10.0)
    };
    let mut h = Host::new(&mut build);
    h.key(Key::Tab, "", &mut build);
    h.key(Key::Enter, "", &mut build);
    assert!(
        h.bench.ui.rect("mode:menu").is_some(),
        "Enter that opens a menu with a selected item must not immediately pick and close it"
    );
    assert_eq!(picked.get(), None);
    h.key(Key::Down, "", &mut build);
    h.key(Key::Enter, "", &mut build);
    assert_eq!(picked.get(), Some("env"));
    assert!(h.bench.ui.rect("mode:menu").is_none());
}

/// Drags `id` by `by` and lets go.
fn drag(h: &mut Host, id: &str, by: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
    let p = h.centre(id);
    let to = Vec2::new(p.x + by.x, p.y + by.y);
    h.press(p, build);
    h.go(to, build);
    h.release(to, build);
}

#[test]
fn a_splitter_grows_its_panel_towards_the_stage_and_keeps_the_range() {
    let t = Tokens::studio();
    for (edge, inwards) in [
        (Edge::Left, Vec2::new(1.0, 0.0)),
        (Edge::Right, Vec2::new(-1.0, 0.0)),
        (Edge::Bottom, Vec2::new(0.0, -1.0)),
    ] {
        let (mut size, range) = (100.0_f32, 60.0..=160.0);
        let mut sizes = Vec::new();
        let mut build = |ui: &mut Ui| {
            let el = splitter("s", &mut size, edge, range.clone())
                .default_size(90.0)
                .el(ui, &t);
            sizes.push(size);
            col([el.w(100.0).h(100.0)]).pad(80.0)
        };
        let mut h = Host::new(&mut build);
        let by = |px: f32| Vec2::new(inwards.x * px, inwards.y * px);
        drag(&mut h, "s", by(25.0), &mut build);
        h.wait(1.0, &mut build);
        drag(&mut h, "s", by(-400.0), &mut build);
        h.wait(1.0, &mut build);
        drag(&mut h, "s", by(400.0), &mut build);
        h.wait(1.0, &mut build);
        h.double_click("s", &mut build);
        drop(build);
        sizes.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        for (got, want) in sizes.iter().zip([100.0, 125.0, 60.0, 160.0, 90.0]) {
            assert!((got - want).abs() < 0.1, "{edge:?} {sizes:?}");
        }
        assert_eq!(sizes.len(), 5, "{edge:?} {sizes:?}");
    }
}

#[test]
fn a_dock_gives_the_stage_what_the_panels_leave() {
    let t = Tokens::studio();
    let (mut left, mut right, mut low) = (80.0_f32, 500.0_f32, f32::NAN);
    let mut open = true;
    let mut build = |ui: &mut Ui, open: bool| {
        dock("d", block(10.0, 10.0).id("stage"))
            .left(DockPanel::new(block(10.0, 10.0).id("rail")).resizable(&mut left, 40.0..=120.0))
            .right(
                DockPanel::new(block(10.0, 10.0))
                    .resizable(&mut right, 50.0..=100.0)
                    .open(open),
            )
            .bottom(DockPanel::new(block(10.0, 10.0)).resizable(&mut low, 30.0..=90.0))
            .el(ui, &t)
    };
    let mut h = Host::new(&mut |ui| build(ui, open));
    let at = |h: &Host, id: &str| h.bench.rect(id);
    let (l, s, r, b) = (
        at(&h, "d::left"),
        at(&h, "stage"),
        at(&h, "d::right"),
        at(&h, "d::bottom"),
    );
    assert_eq!(
        (l.w, r.w, b.h),
        (80.0, 100.0, 30.0),
        "sizes come back in range"
    );
    assert_eq!(at(&h, "rail").w, l.w, "the body fills its panel");
    assert!(l.x + l.w < s.x && s.x + s.w < r.x && s.y + s.h < b.y);
    assert_eq!((r.x + r.w, b.y + b.h, b.w), (400.0, 300.0, 400.0));
    open = false;
    h.wait(2.0, &mut |ui| build(ui, open));
    assert!(h.bench.ui.rect("d::right").is_none(), "it slid away");
    let wide = at(&h, "stage");
    assert_eq!(wide.x + wide.w, 400.0);
    assert_eq!((left, right, low), (80.0, 100.0, 30.0));
}

#[test]
fn fixed_dock_panel_emits_quiet_non_interactive_seam() {
    let t = Tokens::studio();
    let mut build = |ui: &mut Ui| {
        dock("d", block(10.0, 10.0).id("stage"))
            .left(DockPanel::new(block(96.0, 10.0).fixed().id("rail")).seam())
            .el(ui, &t)
    };
    let mut h = Host::new(&mut build);
    let rail = h.bench.rect("d::left");
    let seam = h.bench.rect("d::left::seam");
    let stage = h.bench.rect("stage");
    assert_eq!(seam.w, t.stroke.hairline);
    assert_eq!((seam.x, seam.y, seam.h), (rail.x + rail.w, 0.0, 300.0));
    assert_eq!((stage.x, stage.x + stage.w), (seam.x + seam.w, 400.0));
    h.click(morf_kit::testing::centre(seam), &mut build);
    assert!(!h.bench.ui.hovered("d::left::seam"));
    assert!(!h.bench.ui.focused("d::left::seam"));
}

#[test]
fn context_menu_anchors_at_cursor_flips_at_viewport_edge_and_dismisses() {
    let t = Tokens::studio();
    // 1. Anchored at mid-viewport cursor Point: opens flush at (80, 60), picks item, closes.
    let (mut open, mut picks) = (true, Vec::new());
    let mut pos = Point::new(80.0, 60.0);
    let mut build = |ui: &mut Ui| {
        let (menu, pick) = context_menu(ui, &t, "ctx", pos, &mut open, items());
        picks.extend(pick);
        col([block(400.0, 300.0).id("canvas"), menu])
    };
    let mut h = Host::new(&mut build);
    let popup = h.bench.rect("ctx:menu");
    assert!(
        (popup.x - 80.0).abs() <= 1.0 && (popup.y - 60.0).abs() <= 1.0,
        "context_menu must open flush at cursor: {popup:?}"
    );
    let copy_center = h.centre("ctx:0");
    h.click(copy_center, &mut build);
    h.go(copy_center, &mut build);
    assert!(h.bench.ui.rect("ctx:menu").is_none());
    drop(build);
    assert_eq!((picks, open), (vec![Do::Copy], false));

    // 2. Anchored near bottom-right corner via (f32, f32): Pin::at flips cleanly inside 400x300.
    let (mut open, mut picks) = (true, Vec::new());
    pos = Point::new(390.0, 290.0);
    let mut build = |ui: &mut Ui| {
        let (menu, pick) = context_menu(ui, &t, "ctx_edge", (pos.x, pos.y), &mut open, items());
        picks.extend(pick);
        col([block(400.0, 300.0).id("canvas"), menu])
    };
    let mut h = Host::new(&mut build);
    let popup = h.bench.rect("ctx_edge:menu");
    assert!(
        popup.x >= 0.0
            && popup.y >= 0.0
            && popup.x + popup.w <= 400.5
            && popup.y + popup.h <= 300.5,
        "edge context_menu must stay inside viewport: {popup:?}"
    );
    assert!(
        popup.x + popup.w <= 391.0 && popup.y + popup.h <= 291.0,
        "edge context_menu must flip left/above cursor instead of sitting under it: {popup:?}"
    );
    // Outside click dismisses without picking.
    h.click(Vec2::new(10.0, 10.0), &mut build);
    assert!(h.bench.ui.rect("ctx_edge:menu").is_none());
    drop(build);
    assert_eq!((picks, open), (vec![], false));

    // 3. Escape dismisses cursor-anchored context_menu cleanly without picking.
    let (mut open, mut picks) = (true, Vec::new());
    let mut build = |ui: &mut Ui| {
        let (menu, pick) = context_menu(ui, &t, "ctx_esc", (100.0, 80.0), &mut open, items());
        picks.extend(pick);
        col([block(400.0, 300.0).id("canvas"), menu])
    };
    let mut h = Host::new(&mut build);
    assert!(h.bench.ui.rect("ctx_esc:menu").is_some());
    h.key(Key::Escape, "", &mut build);
    assert!(h.bench.ui.rect("ctx_esc:menu").is_none());
    drop(build);
    assert_eq!((picks, open), (vec![], false));
}

#[test]
fn context_menu_handles_empty_items_nan_pos_and_zero_viewport() {
    let t = Tokens::studio();
    // 1. Empty items closes immediately without emitting a popup.
    let mut open = true;
    let mut build = |ui: &mut Ui| {
        let (menu, pick) = context_menu::<Do>(ui, &t, "ctx_empty", (50.0, 50.0), &mut open, []);
        assert_eq!(pick, None);
        col([block(400.0, 300.0), menu])
    };
    let h = Host::new(&mut build);
    assert!(h.bench.ui.rect("ctx_empty:menu").is_none());
    drop(build);
    assert!(!open, "empty context_menu must close itself");

    // 2. NaN position sanitizes cleanly to finite viewport coordinates without panicking.
    let mut open = true;
    let mut build = |ui: &mut Ui| {
        let (menu, _) = context_menu(
            ui,
            &t,
            "ctx_nan",
            Point::new(f32::NAN, f32::INFINITY),
            &mut open,
            items(),
        );
        col([block(400.0, 300.0), menu])
    };
    let h = Host::new(&mut build);
    let r = h.bench.rect("ctx_nan:menu");
    assert!(
        r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite(),
        "NaN pos must produce finite popup rect: {r:?}"
    );
    drop(build);

    // 3. Zero-size viewport does not panic and produces finite popup bounds.
    let mut open = true;
    let mut bench = morf_kit::testing::Bench::new((0.0, 0.0));
    let mut build = |ui: &mut Ui| {
        let (menu, _) = context_menu(ui, &t, "ctx_zero", (12.0, 12.0), &mut open, items());
        col([menu])
    };
    bench.frame(Default::default(), &mut build);
    let r = bench.rect("ctx_zero:menu");
    assert!(
        r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite(),
        "zero-size viewport must produce finite popup rect: {r:?}"
    );
}
