//! The plugin frame: which zones show, what their buttons say, and where things stand.

use morf::prelude::{El, Key, Rect, Ui, block};
use morf_kit::testing::{Call, Host, Recorder, centre};
use morf_kit::{Tokens, container};
use morf_kit_shell::{DockPanel, ShellAction, plugin_shell, shell_bar};

const SIZE: (f32, f32) = (900.0, 500.0);

fn full<'a>(
    bypass: &'a mut Recorder,
    slot: bool,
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
        ("ab:1", ShellAction::Compare),
        ("undo", ShellAction::Undo),
        ("settings", ShellAction::Settings),
    ] {
        let mut bypass = Recorder::new("bypass", 0.0);
        let mut said = Vec::new();
        let mut build = |ui: &mut Ui| {
            let bar = full(&mut bypass, false, (true, false)).show(ui, &t);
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
        let bar = full(&mut bypass, false, (true, true)).show(ui, &t);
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
            let bar = full(&mut bypass, true, (true, true)).show(ui, &t);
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

#[test]
fn shell_squares_top_bar_and_joins_top_and_left_seams() {
    let t = Tokens::studio();
    let colors = t.color_tokens();
    let mut build = |ui: &mut Ui| {
        ui.set_color_tokens(&colors);
        let bar = shell_bar("s", "Filter").settings().show(ui, &t);
        plugin_shell("s", block(10.0, 10.0).full().id("stage"))
            .top(bar.el)
            .left(DockPanel::new(block(160.0, 10.0).fixed().id("rail")))
            .seams()
            .el(ui, &t)
    };
    let mut h = Host::sized(SIZE, &mut build);
    let bar = h.bench.rect("s");
    let top_seam = h.bench.rect("s::top-seam");
    let left_seam = h.bench.rect("s::dock::left::seam");
    let rail = h.bench.rect("s::dock::left");
    let stage = h.bench.rect("stage");

    assert_eq!((bar.x, bar.y, bar.w), (0.0, 0.0, SIZE.0));
    assert_eq!(
        (top_seam.x, top_seam.y, top_seam.w, top_seam.h),
        (0.0, bar.y + bar.h, SIZE.0, t.stroke.hairline)
    );
    assert_eq!(
        (
            left_seam.x,
            left_seam.y,
            left_seam.w,
            left_seam.y + left_seam.h
        ),
        (
            rail.x + rail.w,
            top_seam.y + top_seam.h,
            t.stroke.hairline,
            SIZE.1
        )
    );
    assert_eq!(
        (stage.x, stage.y, stage.x + stage.w, stage.y + stage.h),
        (
            left_seam.x + left_seam.w,
            top_seam.y + top_seam.h,
            SIZE.0,
            SIZE.1
        )
    );

    // Neither seam accepts pointer interaction or keyboard focus.
    h.click(centre(top_seam), &mut build);
    assert!(!h.bench.ui.hovered("s::top-seam"));
    assert!(!h.bench.ui.focused("s::top-seam"));
    h.click(centre(left_seam), &mut build);
    assert!(!h.bench.ui.hovered("s::dock::left::seam"));
    assert!(!h.bench.ui.focused("s::dock::left::seam"));

    // Top bar meets the window corner square (top-left pixel is bar fill, not canvas page).
    let px = h.bench.render(1.0);
    let data = px.data();
    let corner = [data[0], data[1], data[2]];
    let page = t.color.canvas.to_srgb_rgba8();
    let bar_fill = t.color.surface.to_srgb_rgba8();
    assert_ne!(
        corner,
        [page[0], page[1], page[2]],
        "top bar corner must not be rounded"
    );
    assert!(
        corner
            .iter()
            .zip(&bar_fill[..3])
            .all(|(a, b)| a.abs_diff(*b) <= 2),
        "top-left corner {corner:?} should match bar surface {bar_fill:?}"
    );
}

#[test]
fn plugin_shell_footer_docks_below_stage_with_flush_hairline() {
    let t = Tokens::studio();
    let h = Host::sized(SIZE, &mut |ui: &mut Ui| {
        let bar = shell_bar("s", "Filter").settings().show(ui, &t);
        let stage = block(10.0, 10.0).full().id("stage");
        let foot = morf_kit_controls::info_strip(ui, &t, "Ready").id("footer");
        plugin_shell("s", stage)
            .seams()
            .top(bar.el)
            .footer(foot)
            .el(ui, &t)
    });
    let stage = h.bench.rect("stage");
    let seam = h.bench.rect("s::footer-seam");
    let footer = h.bench.rect("footer");
    assert_eq!(
        (seam.x, seam.y, seam.w, seam.h),
        (0.0, stage.y + stage.h, SIZE.0, t.stroke.hairline)
    );
    assert!((footer.y - (seam.y + seam.h)).abs() < 0.5);
    assert!((footer.y + footer.h - SIZE.1).abs() < 0.5);
    assert!((footer.w - SIZE.0).abs() < 0.5);
}

#[test]
fn upgraded_shell_bar_start_middle_help_bypass_value_and_narrow_centering() {
    let t = Tokens::studio();
    let mut bypass = Recorder::new("bypass", 0.0);
    let mut actions = Vec::new();

    let mut build = |ui: &mut Ui| {
        let bar = shell_bar("s", "Synth")
            .start(block(160.0, 24.0).id("mode_tabs"))
            .middle(block(140.0, 24.0).id("custom_presets"))
            .bypass_value(&mut bypass)
            .help()
            .settings()
            .show(ui, &t);
        actions.extend(bar.action);
        let foot = morf_kit_controls::info_strip(ui, &t, "Idle");
        plugin_shell("s", El::empty())
            .seams()
            .top(bar.el)
            .footer(foot)
            .el(ui, &t)
    };

    // Narrow viewport where wide start tabs would collide under naive equal-sides centering.
    let narrow = (520.0, 320.0);
    let mut h = Host::sized(narrow, &mut build);
    // Run second frame so measured slack centering activates using bar::start/middle/end rects.
    h.bench.frame(Default::default(), &mut build);

    let start_r = h.bench.rect("bar::start");
    let mid_r = h.bench.rect("bar::middle");
    let end_r = h.bench.rect("bar::end");
    assert!(start_r.x >= 0.0);
    assert!(
        start_r.x + start_r.w <= mid_r.x + 0.5,
        "start must not overlap middle on narrow viewport: start={start_r:?}, mid={mid_r:?}"
    );
    assert!(
        mid_r.x + mid_r.w <= end_r.x + 0.5,
        "middle must not overlap end on narrow viewport: mid={mid_r:?}, end={end_r:?}"
    );
    assert!(
        end_r.x + end_r.w <= narrow.0 + 0.5,
        "end must stay inside narrow viewport: end={end_r:?}"
    );

    // Help button emits ShellAction::Help.
    let help_pt = h.centre("s::help");
    h.click(help_pt, &mut build);

    // Value-bound bypass button toggles atomically and reports Active/Bypassed to info_strip.
    let bypass_pt = h.centre("bypass");
    h.go(bypass_pt, &mut build);
    let active_scene = format!("{:?}", h.bench.ui.scene().commands);
    assert!(
        active_scene.contains("\"Active\""),
        "unbypassed power button must report Active"
    );
    h.click(bypass_pt, &mut build);
    h.go(bypass_pt, &mut build);
    let bypassed_scene = format!("{:?}", h.bench.ui.scene().commands);
    assert!(
        bypassed_scene.contains("\"Bypassed\""),
        "bypassed power button must report Bypassed"
    );

    drop(build);
    assert_eq!(actions, [ShellAction::Help]);
    assert_eq!(bypass.calls, [Call::Begin, Call::Set(1.0), Call::End]);
}

#[test]
fn shell_bar_long_preset_shrinks_without_pushing_settings_past_bar_edge() {
    let t = Tokens::studio();
    let long_name = "Ultra Wide Vintage Analog Tape Saturation & Chorus Pad (01234)";
    assert_eq!(long_name.len(), 62);

    for width in [640.0_f32, 480.0_f32] {
        let mut bypass = Recorder::new("bypass", 0.0);
        let mut build = |ui: &mut Ui| {
            let bar = shell_bar("s", "Filter")
                .preset(long_name, true)
                .compare(false)
                .history(true, true)
                .bypass(&mut bypass)
                .help()
                .settings()
                .show(ui, &t);
            plugin_shell("s", El::empty()).top(bar.el).el(ui, &t)
        };
        let mut h = Host::sized((width, 320.0), &mut build);
        assert!(
            h.bench.ui.is_animating(),
            "w={width}: unmeasured frame 1 must request follow-up settle frame"
        );
        // Check settled measured frames (frame 2 and frame 3 fixed-point stability).
        for frame in 2..=3 {
            h.bench.frame(Default::default(), &mut build);
            let start = h.bench.rect("bar::start");
            let mid = h.bench.rect("bar::middle");
            let end = h.bench.rect("bar::end");
            let settings = h.bench.rect("s::settings");
            assert!(
                start.x >= 0.0 && start.x + start.w <= mid.x + 0.5,
                "w={width} f={frame}: start={start:?} overlaps mid={mid:?}"
            );
            assert!(
                mid.x + mid.w <= end.x + 0.5,
                "w={width} f={frame}: mid={mid:?} overlaps end={end:?}"
            );
            assert!(
                end.x + end.w <= width + 0.5 && settings.x + settings.w <= width + 0.5,
                "w={width} f={frame}: settings={settings:?} / end={end:?} overflowed bar width {width}"
            );
        }
        assert!(
            !h.bench.ui.is_animating(),
            "w={width}: bar must settle to 0-Hz idle once measured"
        );
    }
}

#[test]
fn shell_bar_centers_within_its_own_width_inside_wider_viewport() {
    let t = Tokens::studio();
    let mut build = |ui: &mut Ui| {
        let bar = shell_bar("s", "Synth")
            .preset("Init", false)
            .settings()
            .show(ui, &t);
        morf::prelude::row([bar.el.w(500.0)]).w(1200.0).h(120.0)
    };
    let mut h = Host::sized((1200.0, 120.0), &mut build);
    // Run frame 2 so measured slack centering runs using bar's own 500 px rect.
    h.bench.frame(Default::default(), &mut build);

    let bar_r = h.bench.rect("s");
    let mid_r = h.bench.rect("bar::middle");
    let end_r = h.bench.rect("bar::end");
    assert!(
        (bar_r.w - 500.0).abs() < 1.0,
        "outer bar should be 500 px wide: {bar_r:?}"
    );
    let mid_center = mid_r.x + mid_r.w * 0.5;
    let bar_center = bar_r.x + bar_r.w * 0.5;
    assert!(
        (mid_center - bar_center).abs() < 1.5,
        "middle must center on bar ({bar_center}), not viewport (600): mid={mid_r:?}"
    );
    assert!(
        end_r.x + end_r.w <= bar_r.x + bar_r.w + 0.5,
        "end zone must stay inside 500 px bar: end={end_r:?}, bar={bar_r:?}"
    );
}

#[test]
fn shell_bar_settles_in_one_frame_across_preset_changes_and_resizes() {
    let t = Tokens::studio();
    let long_name = "Ultra Wide Vintage Analog Tape Saturation & Chorus Pad (01234)";
    assert_eq!(long_name.len(), 62);

    // Exercise both ew > sw (compact start) and sw > ew (wide start tabs).
    for wide_start in [false, true] {
        let mut preset: &str = "Init";
        let mut bypass = Recorder::new("bypass", 0.0);
        let step = |ui: &mut Ui, preset: &str, bypass: &mut Recorder| {
            let mut bar = shell_bar("s", "Filter");
            if wide_start {
                bar = bar.start(block(140.0, 24.0).id("wide_tabs"));
            }
            let out = bar
                .preset(preset, true)
                .compare(false)
                .history(true, true)
                .bypass(bypass)
                .help()
                .settings()
                .show(ui, &t);
            plugin_shell("s", El::empty()).top(out.el).el(ui, &t)
        };

        let mut h = Host::sized((640.0, 320.0), &mut |ui| step(ui, preset, &mut bypass));
        // Settle initial boot measurement once.
        h.bench
            .frame(Default::default(), &mut |ui| step(ui, preset, &mut bypass));

        let transitions: &[(&str, f32, &str)] = &[
            (long_name, 640.0, "Init -> 62-char at 640"),
            ("Init", 640.0, "62-char -> Init at 640"),
            (long_name, 1200.0, "Init -> 62-char at 1200"),
            (long_name, 640.0, "resize 1200 -> 640"),
            (long_name, 480.0, "resize 640 -> 480"),
            (long_name, 1200.0, "resize 480 -> 1200"),
        ];

        for &(next_preset, next_w, label) in transitions {
            preset = next_preset;
            h.bench.size = (next_w, 320.0);

            // First frame after preset/size change.
            h.bench
                .frame(Default::default(), &mut |ui| step(ui, preset, &mut bypass));
            let first_mid = h.bench.rect("bar::middle");
            let first_end = h.bench.rect("bar::end");
            let first_start = h.bench.rect("bar::start");
            assert!(
                first_start.x + first_start.w <= first_mid.x + 0.5
                    && first_mid.x + first_mid.w <= first_end.x + 0.5
                    && first_end.x + first_end.w <= next_w + 0.5,
                "wide_start={wide_start} [{label}] frame 1 overflow/overlap: start={first_start:?} mid={first_mid:?} end={first_end:?}"
            );

            // Second frame (settled reference) must already match frame 1 within 0.5 px.
            h.bench
                .frame(Default::default(), &mut |ui| step(ui, preset, &mut bypass));
            let settled_mid = h.bench.rect("bar::middle");
            let settled_end = h.bench.rect("bar::end");
            assert!(
                (first_mid.x - settled_mid.x).abs() < 0.5
                    && (first_mid.w - settled_mid.w).abs() < 0.5
                    && (first_end.x - settled_end.x).abs() < 0.5,
                "wide_start={wide_start} [{label}] crept between frame 1 and frame 2: first_mid={first_mid:?} settled_mid={settled_mid:?} first_end={first_end:?} settled_end={settled_end:?}"
            );
        }
    }
}

#[test]
fn help_and_settings_buttons_share_control_height() {
    let t = Tokens::studio();
    let h = Host::sized((520.0, 200.0), &mut |ui| {
        let out = shell_bar("s", "Demo").help().settings().show(ui, &t);
        plugin_shell("s", El::empty()).top(out.el).el(ui, &t)
    });
    let help_r = h.bench.rect("s::help");
    let settings_r = h.bench.rect("s::settings");
    assert!(
        (help_r.h - t.size.control).abs() < 0.5 && (settings_r.h - t.size.control).abs() < 0.5,
        "help and settings buttons must match t.size.control ({}): help={help_r:?} settings={settings_r:?}",
        t.size.control
    );
    assert!(
        (help_r.h - settings_r.h).abs() < 0.5,
        "help and settings button heights must match: help={help_r:?} settings={settings_r:?}"
    );
}
