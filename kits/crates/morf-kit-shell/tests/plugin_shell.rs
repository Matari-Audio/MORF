//! The plugin frame: which zones show, what their buttons say, and where things stand.

use morf::prelude::{El, Key, Rect, Ui, block};
use morf_kit::testing::{Call, Host, Recorder, centre};
use morf_kit::{Tokens, container};
use morf_kit_shell::{AbSlot, DockPanel, ShellAction, plugin_shell, shell_bar};

const SIZE: (f32, f32) = (900.0, 500.0);

fn full<'a>(
    bypass: &'a mut Recorder,
    slot: AbSlot,
    can: (bool, bool),
) -> morf_kit_shell::ShellBar<'a> {
    shell_bar("s", "Filter")
        .preset("Warm pad", true)
        .compare(slot)
        .history(can.0, can.1)
        .bypass(bypass)
        .settings()
        .trailing(block(30.0, 10.0).id("meter"))
}

#[test]
fn every_button_says_what_it_is_for() {
    let t = Tokens::studio();
    for (part, want) in [
        ("brand", ShellAction::Brand),
        ("presets", ShellAction::Presets),
        ("prev", ShellAction::PrevPreset),
        ("next", ShellAction::NextPreset),
        ("ab:1", ShellAction::Compare(AbSlot::B)),
        ("undo", ShellAction::Undo),
        ("settings", ShellAction::Settings),
    ] {
        let mut bypass = Recorder::new("bypass", 0.0);
        let mut said = Vec::new();
        let mut build = |ui: &mut Ui| {
            let bar = full(&mut bypass, AbSlot::A, (true, false)).show(ui, &t);
            said.extend(bar.action);
            plugin_shell("s", El::empty()).top(bar.el).el(ui, &t)
        };
        let mut h = Host::sized(SIZE, &mut build);
        let p = h.centre(&format!("s::{part}"));
        h.click(p, &mut build);
        // Nothing to redo, so its button is deaf.
        let p = h.centre("s::redo");
        h.click(p, &mut build);
        drop(build);
        assert_eq!(said, [want], "{part}");
        assert!(bypass.calls.is_empty());
    }
}

#[test]
fn the_power_button_moves_the_bypass_in_one_gesture() {
    let t = Tokens::studio();
    let mut bypass = Recorder::new("bypass", 0.0);
    let mut build = |ui: &mut Ui| {
        let bar = full(&mut bypass, AbSlot::A, (true, true)).show(ui, &t);
        assert_eq!(bar.action, None);
        bar.el
    };
    let mut h = Host::sized(SIZE, &mut build);
    let p = h.centre("s::power");
    h.click(p, &mut build);
    drop(build);
    assert_eq!(bypass.calls, [Call::Begin, Call::Set(1.0), Call::End]);
}

#[test]
fn only_the_zones_asked_for_appear() {
    let t = Tokens::studio();
    let h = Host::sized(SIZE, &mut |ui: &mut Ui| {
        shell_bar("s", "Filter").show(ui, &t).el
    });
    assert!(h.bench.ui.rect("s::brand").is_some());
    for part in [
        "presets", "prev", "next", "ab", "undo", "redo", "power", "settings",
    ] {
        assert!(h.bench.ui.rect(format!("s::{part}")).is_none(), "{part}");
    }
}

#[test]
fn the_preset_stays_centred_and_nothing_overlaps_down_to_a_small_window() {
    let t = Tokens::studio();
    for width in [560.0, SIZE.0, 1600.0] {
        let mut bypass = Recorder::new("bypass", 0.0);
        let mut build = |ui: &mut Ui| {
            let bar = full(&mut bypass, AbSlot::B, (true, true)).show(ui, &t);
            plugin_shell("s", El::empty()).top(bar.el).el(ui, &t)
        };
        let h = Host::sized((width, 400.0), &mut build);
        let at = |id: &str| h.bench.rect(id);
        let (prev, next) = (at("s::prev"), at("s::next"));
        let middle = (prev.x + next.x + next.w) / 2.0;
        assert!((middle - width / 2.0).abs() < 1.0, "{width}: {middle}");
        let order: Vec<Rect> = [
            "s::brand",
            "s::prev",
            "s::presets",
            "s::next",
            "s::ab",
            "s::undo",
            "s::redo",
            "meter",
            "s::power",
            "s::settings",
        ]
        .map(at)
        .to_vec();
        for pair in order.windows(2) {
            assert!(
                pair[0].x + pair[0].w <= pair[1].x + 0.5,
                "{width}: {order:?}"
            );
        }
        assert!(
            order.iter().all(|r| r.x >= 0.0 && r.x + r.w <= width),
            "{width}: {order:?}"
        );
    }
}

#[test]
fn the_frame_stacks_bar_dock_and_overlay() {
    let t = Tokens::studio();
    let (mut rail, mut side, mut low) = (120.0_f32, 200.0_f32, 90.0_f32);
    let mut covered = false;
    let mut build = |ui: &mut Ui, covered: bool| {
        let bar = shell_bar("s", "Filter").settings().show(ui, &t);
        let body = |id: &str| container::group(&t, [block(10.0, 10.0)]).id(id);
        plugin_shell("s", body("stage"))
            .top(bar.el)
            .left(DockPanel::new(body("rail")).resizable(&mut rail, 80.0..=200.0))
            .right(DockPanel::new(body("side")).resizable(&mut side, 80.0..=300.0))
            .drawer(DockPanel::new(body("low")).resizable(&mut low, 60.0..=200.0))
            .overlay(covered.then(|| block(0.0, 0.0).full().id("modal")))
            .el(ui, &t)
    };
    let mut h = Host::sized(SIZE, &mut |ui| build(ui, covered));
    let at = |h: &Host, id: &str| h.bench.rect(id);
    let (bar, stage) = (at(&h, "s"), at(&h, "stage"));
    assert_eq!((bar.x, bar.y, bar.w), (0.0, 0.0, SIZE.0));
    assert!(at(&h, "rail").x < stage.x && stage.x < at(&h, "side").x);
    assert!(bar.y + bar.h <= stage.y && stage.y + stage.h <= at(&h, "low").y);
    let foot = at(&h, "low");
    assert!((foot.y + foot.h - SIZE.1).abs() < 0.5);
    covered = true;
    h.key(Key::Home, "", &mut |ui| build(ui, covered));
    let modal = at(&h, "modal");
    assert_eq!((modal.w, modal.h), SIZE);
    h.go(centre(stage), &mut |ui| build(ui, covered));
    assert!(h.bench.ui.hovered("modal"), "the overlay takes the pointer");
}
