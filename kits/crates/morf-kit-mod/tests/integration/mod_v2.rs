use std::cell::RefCell;

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{A11y, Button, Id, Key, Mods, Vec2, block, col, row};
use morf_kit::Tokens;
use morf_kit::behavior::{Cx, DragValue};
use morf_kit::testing::Host;
use morf_kit_mod::{
    ModBadgeAction, ModDepthBadge, ModInspectorAction, ModInspectorRowConfig, ModMode, ModPolarity,
    ModReadout, ModRouteId, ModRouteSample, ModSourceAction, ModSourcePill, ModTargetSummary,
    PortAnchor, RouteInspectorRow, active_mod_source, cable_endpoints_anchored, cable_endpoints_in,
    format_depth_percent, mod_depth_badge, mod_drop_target, mod_inspector_row,
    mod_inspector_row_interactive, mod_inspector_row_with, mod_source_pill,
};

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

// ---------------------------------------------------------------------------
// 1. ModTargetSummary & ModReadout
// ---------------------------------------------------------------------------

#[test]
fn target_summary_handles_empty_and_disabled_routes() {
    let empty = ModTargetSummary::from_routes(0.4, &[]);
    assert!(!empty.is_modulated());
    assert_eq!(empty.active_count, 0);
    assert_eq!(empty.primary_tone_slot, None);
    assert!(approx(empty.lo, 0.4));
    assert!(approx(empty.hi, 0.4));
    assert!(approx(empty.live_norm, 0.4));
    assert!(approx(empty.net_delta, 0.0));
    assert!(empty.to_mod_reach(&Tokens::studio()).is_none());

    let disabled_only = [ModRouteSample {
        depth: 0.75,
        live_offset: 0.5,
        polarity: ModPolarity::Bipolar,
        mode: ModMode::Add,
        tone_slot: 3,
        enabled: false,
    }];
    let summary = ModTargetSummary::from_routes(0.4, &disabled_only);
    assert_eq!(summary, empty);
}

#[test]
fn target_summary_aggregates_unipolar_bipolar_multiply_and_clamping() {
    let routes = [
        ModRouteSample {
            depth: 0.25,
            live_offset: 0.15,
            polarity: ModPolarity::Unipolar,
            mode: ModMode::Add,
            tone_slot: 1,
            enabled: true,
        },
        ModRouteSample {
            depth: -0.40,
            live_offset: -0.25,
            polarity: ModPolarity::Bipolar,
            mode: ModMode::Add,
            tone_slot: 4,
            enabled: true,
        },
        ModRouteSample {
            depth: 0.90,
            live_offset: 0.90,
            polarity: ModPolarity::Bipolar,
            mode: ModMode::Add,
            tone_slot: 7,
            enabled: false,
        },
    ];
    let s = ModTargetSummary::from_routes(0.5, &routes);
    assert!(s.is_modulated());
    assert_eq!(s.active_count, 2);
    // Strongest enabled route is slot 4 (|-0.40| > |0.25|); disabled slot 7 is ignored.
    assert_eq!(s.primary_tone_slot, Some(4));
    // lo = 0.5 - 0.40 = 0.10; hi = 0.5 + 0.25 + 0.40 = 1.15 -> clamped to 1.0
    assert!(approx(s.lo, 0.10), "got lo={}", s.lo);
    assert!(approx(s.hi, 1.0), "got hi={}", s.hi);
    // live = 0.5 + 0.15 - 0.25 = 0.40
    assert!(approx(s.live_norm, 0.40), "got live={}", s.live_norm);
    // net_delta = 0.25 + (-0.40) = -0.15
    assert!(approx(s.net_delta, -0.15), "got delta={}", s.net_delta);

    let reach = s
        .to_mod_reach(&Tokens::studio())
        .expect("modulated summary yields ModReach");
    assert!(approx(reach.lo, s.lo));
    assert!(approx(reach.hi, s.hi));
    assert_eq!(reach.live, Some(s.live_norm));

    // Multiplicative route scales by base_norm.
    let mul = ModTargetSummary::from_routes(
        0.5,
        &[ModRouteSample {
            depth: 0.6,
            live_offset: 0.2,
            polarity: ModPolarity::Unipolar,
            mode: ModMode::Multiply,
            tone_slot: 2,
            enabled: true,
        }],
    );
    // effective = 0.6 * 0.5 = 0.3 -> [0.5, 0.8]
    assert!(approx(mul.lo, 0.5));
    assert!(approx(mul.hi, 0.8));
    assert!(approx(mul.live_norm, 0.7));

    // Overflow & non-finite sanitization.
    let extreme = ModTargetSummary::from_routes(
        0.8,
        &[
            ModRouteSample {
                depth: 0.9,
                live_offset: 2.0,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Add,
                tone_slot: 0,
                enabled: true,
            },
            ModRouteSample {
                depth: 0.9,
                live_offset: f32::NAN,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Add,
                tone_slot: 1,
                enabled: true,
            },
            ModRouteSample {
                depth: f32::INFINITY,
                live_offset: 0.0,
                polarity: ModPolarity::Bipolar,
                mode: ModMode::Add,
                tone_slot: 2,
                enabled: true,
            },
        ],
    );
    assert!(extreme.lo >= 0.0 && extreme.lo <= extreme.hi && extreme.hi <= 1.0);
    assert!(approx(extreme.hi, 1.0));
    assert!(approx(extreme.live_norm, 1.0));
    assert!(approx(extreme.net_delta, 1.0));
    assert_eq!(extreme.active_count, 3);
}

#[test]
fn mod_readout_formats_compact_strings() {
    assert_eq!(ModReadout::new("440 Hz").format_compact(), "440 Hz");
    assert_eq!(
        ModReadout::new("440 Hz")
            .with_live("880 Hz")
            .format_compact(),
        "440 Hz → 880 Hz"
    );
    assert_eq!(
        ModReadout::new("440 Hz")
            .with_delta("+50%")
            .format_compact(),
        "440 Hz (+50%)"
    );
    assert_eq!(
        ModReadout::new("440 Hz")
            .with_live("880 Hz")
            .with_delta("+50%")
            .format_compact(),
        "440 Hz → 880 Hz (+50%)"
    );
    let empty_opts = ModReadout {
        base: "0 dB",
        live: Some(""),
        delta: Some(""),
    };
    assert_eq!(empty_opts.to_string(), "0 dB");
}

// ---------------------------------------------------------------------------
// 2. cable_endpoints_in & cable_endpoints_anchored
// ---------------------------------------------------------------------------

#[test]
fn cable_endpoints_project_into_container_local_coordinates() {
    #[derive(Default)]
    struct State {
        center: Option<(Point, Point)>,
        anchored: Option<(Point, Point)>,
        missing: Option<(Point, Point)>,
    }
    let state = RefCell::new(State {
        missing: Some((Point::new(0.0, 0.0), Point::new(0.0, 0.0))),
        ..State::default()
    });

    let mut build = |ui: &mut Ui| {
        let mut s = state.borrow_mut();
        s.center = cable_endpoints_in(ui, "patchbay", "src-port", "tgt-port");
        s.anchored = cable_endpoints_anchored(
            ui,
            "patchbay",
            "src-port",
            PortAnchor::Bottom,
            "tgt-port",
            PortAnchor::Top,
        );
        s.missing = cable_endpoints_in(ui, "patchbay", "src-port", "does-not-exist");

        // Offset the patchbay container so container origin != (0, 0).
        col([
            block(40.0, 30.0),
            row([
                block(25.0, 10.0),
                col([
                    block(80.0, 20.0).id("src-port"),
                    block(80.0, 20.0).id("tgt-port"),
                ])
                .gap(40.0)
                .id("patchbay"),
            ]),
        ])
    };

    let mut h = Host::sized((320.0, 240.0), &mut build);
    // Second frame reads rects produced by the first paint.
    h.go(Vec2::new(1.0, 1.0), &mut build);

    let container = h.bench.rect("patchbay");
    assert!(container.x > 20.0 && container.y > 20.0);

    let s = state.borrow();
    let (from, to) = s
        .center
        .expect("laid out ports yield container-local centres");
    assert!(approx(from.x, 40.0), "expected local x=40, got {}", from.x);
    assert!(approx(from.y, 10.0), "expected local y=10, got {}", from.y);
    assert!(approx(to.x, 40.0), "expected local x=40, got {}", to.x);
    assert!(approx(to.y, 70.0), "expected local y=70, got {}", to.y);

    let (afrom, ato) = s.anchored.expect("anchored ports resolve bottom->top");
    assert!(approx(afrom.x, 40.0) && approx(afrom.y, 20.0));
    assert!(approx(ato.x, 40.0) && approx(ato.y, 60.0));

    assert!(s.missing.is_none());
}

// ---------------------------------------------------------------------------
// 3. mod_depth_badge (drag, Shift fine, Escape cancel, double-click, R-click, click)
// ---------------------------------------------------------------------------

#[test]
fn mod_depth_badge_supports_drag_fine_escape_reset_inspect_and_remove() {
    #[derive(Default)]
    struct State {
        depth: f32,
        actions: Vec<ModBadgeAction>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State::default());

    let mut build = |ui: &mut Ui| {
        let cur_depth = state.borrow().depth;
        let spec = ModDepthBadge::new("badge-1", cur_depth)
            .polarity(ModPolarity::Bipolar)
            .tone_slot(Some(2))
            .tooltip(Some("LFO 1 → Cutoff"));
        let (el, act) = mod_depth_badge(ui, &t, &spec);
        let mut s = state.borrow_mut();
        match act {
            ModBadgeAction::SetDepth(d) | ModBadgeAction::CommitDepth(d) => s.depth = d,
            ModBadgeAction::None | ModBadgeAction::Inspect | ModBadgeAction::Remove => {}
        }
        if act != ModBadgeAction::None {
            s.actions.push(act);
        }
        row([el]).pad(24.0)
    };

    let mut h = Host::sized((200.0, 200.0), &mut build);
    let c = h.centre("badge-1");

    // 1. Single primary click -> Inspect (no depth mutation).
    state.borrow_mut().actions.clear();
    h.click(c, &mut build);
    assert_eq!(state.borrow().actions, vec![ModBadgeAction::Inspect]);
    assert!(approx(state.borrow().depth, 0.0));

    // Advance past double-click window before starting a new primary drag at the same point.
    h.wait(1.0, &mut build);

    // 2. Vertical drag upward 30 px (throw = 120 px -> +0.25 norm -> +0.50 bipolar depth).
    state.borrow_mut().actions.clear();
    h.press(c, &mut build);
    h.go(Vec2::new(c.x, c.y - 30.0), &mut build);
    h.release(Vec2::new(c.x, c.y - 30.0), &mut build);
    {
        let s = state.borrow();
        assert!(
            s.actions
                .iter()
                .any(|a| matches!(a, ModBadgeAction::SetDepth(d) if *d > 0.45)),
            "expected SetDepth preview during drag, got {:?}",
            s.actions
        );
        assert!(
            matches!(s.actions.last(), Some(ModBadgeAction::CommitDepth(d)) if approx(*d, 0.5)),
            "expected CommitDepth(0.5) on release, got {:?}",
            s.actions
        );
        assert!(approx(s.depth, 0.5));
    }

    h.wait(1.0, &mut build);

    // 3. Shift fine drag upward 30 px moves 10x less (+0.05 depth -> 0.55).
    state.borrow_mut().actions.clear();
    h.press(c, &mut build);
    h.send(
        |i| {
            i.moved(
                Vec2::new(c.x, c.y - 30.0),
                Mods {
                    shift: true,
                    ..Mods::default()
                },
            )
        },
        &mut build,
    );
    h.release(Vec2::new(c.x, c.y - 30.0), &mut build);
    // Clear Shift modifier on InputState after fine drag finishes.
    h.send(|i| i.moved(c, Mods::default()), &mut build);
    assert!(
        approx(state.borrow().depth, 0.55),
        "Shift fine drag should move +0.05 to 0.55, got {}",
        state.borrow().depth
    );

    h.wait(1.0, &mut build);

    // 4. Escape mid-drag cancels and restores exact pre-drag depth (0.55).
    state.borrow_mut().actions.clear();
    h.press(c, &mut build);
    h.go(Vec2::new(c.x, c.y - 60.0), &mut build);
    assert!(
        state.borrow().depth > 0.9,
        "drag should preview high before Escape"
    );
    h.key(Key::Escape, "", &mut build);
    h.release(Vec2::new(c.x, c.y - 60.0), &mut build);
    assert!(
        approx(state.borrow().depth, 0.55),
        "Escape must restore exact prior depth 0.55, got {}",
        state.borrow().depth
    );

    h.wait(1.0, &mut build);

    // 5. Double-click resets depth to 0.0 and release of the second click must NOT fire Inspect.
    state.borrow_mut().actions.clear();
    h.double_click("badge-1", &mut build);
    {
        let s = state.borrow();
        assert!(
            approx(s.depth, 0.0),
            "double-click should reset to 0.0, got {}",
            s.depth
        );
        assert!(
            matches!(s.actions.last(), Some(ModBadgeAction::CommitDepth(d)) if approx(*d, 0.0)),
            "expected trailing CommitDepth(0.0) without a post-reset Inspect, got {:?}",
            s.actions
        );
    }

    // 6. Right-click (`Button::Secondary`) emits Remove.
    state.borrow_mut().actions.clear();
    h.go(c, &mut build);
    h.button(Button::Secondary, true, c, &mut build);
    h.button(Button::Secondary, false, c, &mut build);
    assert_eq!(state.borrow().actions, vec![ModBadgeAction::Remove]);
}

// ---------------------------------------------------------------------------
// 4. mod_source_pill + mod_drop_target (drag-and-drop AND click-to-arm + Esc)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestSource {
    Lfo1,
    Env1,
}

#[test]
fn mod_source_pill_and_drop_target_support_drag_drop_and_click_to_arm() {
    #[derive(Default)]
    struct State {
        src_actions: Vec<(TestSource, ModSourceAction)>,
        connected_a: Vec<TestSource>,
        connected_b: Vec<TestSource>,
        target_a_ready: bool,
        target_a_hovered: bool,
        target_b_ready: bool,
        active_now: Option<TestSource>,
    }

    let t = Tokens::studio();
    let state = RefCell::new(State::default());

    let mut build = |ui: &mut Ui| {
        let mut s = state.borrow_mut();

        let (lfo_el, lfo_act) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-lfo", "LFO 1")
                .tone_slot(Some(0))
                .route_count(2),
            TestSource::Lfo1,
        );
        if lfo_act != ModSourceAction::None {
            s.src_actions.push((TestSource::Lfo1, lfo_act));
        }

        let (env_el, env_act) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-env", "ENV 1").tone_slot(Some(2)),
            TestSource::Env1,
        );
        if env_act != ModSourceAction::None {
            s.src_actions.push((TestSource::Env1, env_act));
        }

        // Target A accepts all sources and wraps a child element with its own interactive id.
        let child_a = block(72.0, 28.0).id("knob-cutoff");
        let drop_a = mod_drop_target(ui, &t, "tgt-a", child_a, |_| true);
        s.target_a_ready = drop_a.ready;
        s.target_a_hovered = drop_a.hovered;
        if let Some(src) = drop_a.connected {
            s.connected_a.push(src);
        }

        // Target B only accepts Env1 (incompatible with Lfo1).
        let child_b = block(72.0, 28.0);
        let drop_b = mod_drop_target(ui, &t, "tgt-b", child_b, |src| *src == TestSource::Env1);
        s.target_b_ready = drop_b.ready;
        if let Some(src) = drop_b.connected {
            s.connected_b.push(src);
        }

        s.active_now = active_mod_source::<TestSource>(ui);

        col([
            row([lfo_el, env_el]).gap(12.0),
            row([drop_a.el, drop_b.el]).gap(12.0),
        ])
        .gap(20.0)
        .pad(16.0)
    };

    let mut h = Host::sized((360.0, 200.0), &mut build);
    let lfo_pt = h.centre("src-lfo");
    let env_pt = h.centre("src-env");
    let tgt_a_pt = h.centre("tgt-a");
    let tgt_b_pt = h.centre("tgt-b");

    // --- Path A: Drag-and-drop LFO 1 onto compatible Target A ---
    h.go(lfo_pt, &mut build);
    h.press(lfo_pt, &mut build);
    h.go(tgt_a_pt, &mut build);
    {
        let s = state.borrow();
        assert!(
            s.src_actions
                .contains(&(TestSource::Lfo1, ModSourceAction::DragStarted)),
            "expected DragStarted on lift, got {:?}",
            s.src_actions
        );
        assert_eq!(s.active_now, Some(TestSource::Lfo1));
        assert!(
            s.target_a_ready,
            "compatible target A must highlight as ready"
        );
        assert!(s.target_a_hovered, "hovered target A must report hovered");
        assert!(
            !s.target_b_ready,
            "incompatible target B must NOT highlight for LFO 1"
        );
    }

    h.release(tgt_a_pt, &mut build);
    {
        let s = state.borrow();
        assert_eq!(s.connected_a, vec![TestSource::Lfo1]);
        assert!(s.connected_b.is_empty());
        assert_eq!(s.active_now, None);
        assert!(!s.target_a_ready);
    }

    // --- Path B: Drag LFO 1 onto INCOMPATIBLE Target B -> rejected ---
    h.go(lfo_pt, &mut build);
    h.press(lfo_pt, &mut build);
    h.go(tgt_b_pt, &mut build);
    h.release(tgt_b_pt, &mut build);
    assert!(
        state.borrow().connected_b.is_empty(),
        "incompatible target B must reject LFO 1 drop"
    );

    // --- Path C: Click-to-arm ENV 1 + click Target A -> connects & disarms ---
    {
        let mut s = state.borrow_mut();
        s.src_actions.clear();
        s.connected_a.clear();
    }
    h.click(env_pt, &mut build);
    {
        let s = state.borrow();
        assert_eq!(
            s.src_actions,
            vec![(TestSource::Env1, ModSourceAction::Armed)]
        );
        assert_eq!(s.active_now, Some(TestSource::Env1));
        assert!(s.target_a_ready);
        assert!(s.target_b_ready, "target B accepts ENV 1");
    }

    // Hover and click Target A (even though it wraps a named inner child `knob-cutoff`).
    h.go(tgt_a_pt, &mut build);
    assert!(state.borrow().target_a_hovered);
    h.click(tgt_a_pt, &mut build);
    {
        let s = state.borrow();
        assert_eq!(s.connected_a, vec![TestSource::Env1]);
        assert_eq!(s.active_now, None);
        assert!(!s.target_a_ready);
    }

    // --- Path D: Click-to-arm LFO 1 + Escape cancel ---
    state.borrow_mut().src_actions.clear();
    h.click(lfo_pt, &mut build);
    {
        let s = state.borrow();
        assert_eq!(
            s.src_actions,
            vec![(TestSource::Lfo1, ModSourceAction::Armed)]
        );
        assert_eq!(s.active_now, Some(TestSource::Lfo1));
        assert!(s.target_a_ready);
    }

    state.borrow_mut().src_actions.clear();
    h.key(Key::Escape, "", &mut build);
    {
        let s = state.borrow();
        assert_eq!(
            s.src_actions,
            vec![(TestSource::Lfo1, ModSourceAction::Cancelled)]
        );
        assert_eq!(s.active_now, None);
        assert!(!s.target_a_ready);
    }

    // --- Path E: Click-to-arm then click same pill again -> Disarmed ---
    state.borrow_mut().src_actions.clear();
    h.click(lfo_pt, &mut build);
    assert_eq!(
        state.borrow().src_actions,
        vec![(TestSource::Lfo1, ModSourceAction::Armed)]
    );
    state.borrow_mut().src_actions.clear();
    h.click(lfo_pt, &mut build);
    assert_eq!(
        state.borrow().src_actions,
        vec![(TestSource::Lfo1, ModSourceAction::Disarmed)]
    );
    assert_eq!(state.borrow().active_now, None);
}

// ---------------------------------------------------------------------------
// 5. mod_inspector_row (backwards-compat) & mod_inspector_row_interactive
// ---------------------------------------------------------------------------

fn sample_row(id: u64, depth: f32) -> RouteInspectorRow {
    RouteInspectorRow {
        id: ModRouteId::new(id),
        source_label: "LFO 1".to_owned(),
        target_label: "Cutoff".to_owned(),
        depth,
        depth_text: format_depth_percent(depth, ModPolarity::Bipolar),
        polarity: ModPolarity::Bipolar,
        mode: ModMode::Add,
        has_remap: false,
        bypassed: false,
        solo: false,
        audible: true,
        selected: false,
        auditioning: false,
        accent_slot: Some(1),
    }
}

#[test]
fn mod_inspector_row_preserves_compact_api_and_supports_inline_depth_and_invert() {
    struct State {
        depth: f32,
        actions: Vec<ModInspectorAction>,
        compact_actions: Vec<ModInspectorAction>,
    }

    let t = Tokens::studio();
    let state = RefCell::new(State {
        depth: 0.25,
        actions: Vec::new(),
        compact_actions: Vec::new(),
    });

    let mut build = |ui: &mut Ui| {
        let cur_depth = state.borrow().depth;

        let compact_spec = sample_row(1, 0.4);
        let (compact_el, c_acts) = mod_inspector_row(ui, &t, &compact_spec);

        let inter_spec = sample_row(2, cur_depth);
        let (inter_el, i_acts) = mod_inspector_row_interactive(ui, &t, &inter_spec);

        let minimal_spec = sample_row(3, 0.5);
        let (minimal_el, _) = mod_inspector_row_with(
            ui,
            &t,
            &minimal_spec,
            ModInspectorRowConfig {
                inline_depth_bar: true,
                show_invert: true,
                show_remap: false,
                show_solo: false,
            },
        );

        let mut s = state.borrow_mut();
        s.compact_actions.extend(c_acts);
        for a in &i_acts {
            match *a {
                ModInspectorAction::SetDepth(_, d) | ModInspectorAction::CommitDepth(_, d) => {
                    s.depth = d;
                }
                ModInspectorAction::Invert(_) => s.depth = -s.depth,
                _ => {}
            }
        }
        s.actions.extend(i_acts);

        col([compact_el, inter_el, minimal_el]).gap(8.0).pad(12.0)
    };

    let mut h = Host::sized((520.0, 220.0), &mut build);

    // 1. Compact row delete chip works identically to existing callers.
    let del_pt = h.centre("mod-route-1-del");
    h.click(del_pt, &mut build);
    assert!(
        state
            .borrow()
            .compact_actions
            .contains(&ModInspectorAction::Delete(ModRouteId::new(1))),
        "compact row delete failed: {:?}",
        state.borrow().compact_actions
    );

    // 2. Interactive row inline depth bar drag emits SetDepth + CommitDepth.
    let depth_id = Id::of("mod-route-2").join("depth");
    let depth_rect = h.bench.rect(&depth_id);
    assert!(
        depth_rect.w >= 60.0,
        "inline depth bar should have generous width"
    );
    let bar_c = h.centre(&depth_id);
    state.borrow_mut().actions.clear();
    h.press(bar_c, &mut build);
    h.go(
        Vec2::new(bar_c.x + depth_rect.w * 0.25, bar_c.y),
        &mut build,
    );
    h.release(
        Vec2::new(bar_c.x + depth_rect.w * 0.25, bar_c.y),
        &mut build,
    );
    let dragged_depth = {
        let s = state.borrow();
        assert!(
            s.actions.iter().any(
                |a| matches!(a, ModInspectorAction::SetDepth(id, _) if *id == ModRouteId::new(2))
            ),
            "expected SetDepth while dragging inline bar, got {:?}",
            s.actions
        );
        assert!(
            s.actions.iter().any(|a| matches!(
                a,
                ModInspectorAction::CommitDepth(id, d) if *id == ModRouteId::new(2) && *d > 0.6
            )),
            "expected CommitDepth > 0.6 after +25% bar drag, got {:?}",
            s.actions
        );
        s.depth
    };

    // 3. Interactive row Invert chip emits Invert and flips sign.
    let inv_id = Id::of("mod-route-2").join("inv");
    let inv_pt = h.centre(&inv_id);
    state.borrow_mut().actions.clear();
    h.click(inv_pt, &mut build);
    {
        let s = state.borrow();
        assert!(
            s.actions
                .contains(&ModInspectorAction::Invert(ModRouteId::new(2))),
            "expected Invert action, got {:?}",
            s.actions
        );
        assert!(
            approx(s.depth, -dragged_depth),
            "Invert should flip sign from {dragged_depth} to {}, got {}",
            -dragged_depth,
            s.depth
        );
    }

    // 4. Double-click on inline depth bar resets depth to 0.0 (single CommitDepth, no SetDepth).
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.double_click(&depth_id, &mut build);
    {
        let s = state.borrow();
        assert!(
            approx(s.depth, 0.0),
            "double-click on inline depth bar should reset to 0.0, got {}",
            s.depth
        );
        assert!(
            s.actions.iter().any(|a| matches!(
                a,
                ModInspectorAction::CommitDepth(id, d) if *id == ModRouteId::new(2) && approx(*d, 0.0)
            )),
            "expected CommitDepth(0.0) on double-click reset, got {:?}",
            s.actions
        );
        assert!(
            !s.actions
                .iter()
                .any(|a| matches!(a, ModInspectorAction::SetDepth(_, _))),
            "double-click reset must emit CommitDepth without a duplicate SetDepth: {:?}",
            s.actions
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Jester regression tests (a..g + Escape non-cascade + summary overflow)
// ---------------------------------------------------------------------------

#[test]
fn target_summary_guards_f32_max_overflow_and_multiply_at_zero_base() {
    // Finite f32::MAX / -f32::MAX live offsets must never overflow to NaN/Inf.
    let overflow = ModTargetSummary::from_routes(
        0.5,
        &[
            ModRouteSample {
                depth: 0.4,
                live_offset: f32::MAX,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Add,
                tone_slot: 0,
                enabled: true,
            },
            ModRouteSample {
                depth: 0.4,
                live_offset: f32::MAX,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Add,
                tone_slot: 1,
                enabled: true,
            },
            ModRouteSample {
                depth: -0.2,
                live_offset: -f32::MAX,
                polarity: ModPolarity::Bipolar,
                mode: ModMode::Add,
                tone_slot: 2,
                enabled: true,
            },
        ],
    );
    assert!(overflow.live_norm.is_finite());
    assert!((0.0..=1.0).contains(&overflow.live_norm));

    // At base == 0.0, a zeroed Multiply route (effective == 0.0) must not beat an active Add route.
    let zero_base = ModTargetSummary::from_routes(
        0.0,
        &[
            ModRouteSample {
                depth: 0.9,
                live_offset: 0.0,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Multiply,
                tone_slot: 5,
                enabled: true,
            },
            ModRouteSample {
                depth: 0.2,
                live_offset: 0.1,
                polarity: ModPolarity::Unipolar,
                mode: ModMode::Add,
                tone_slot: 2,
                enabled: true,
            },
        ],
    );
    assert_eq!(
        zero_base.primary_tone_slot,
        Some(2),
        "active Add route should beat zeroed Multiply route at base == 0.0"
    );
}

#[test]
fn mod_drop_target_wraps_real_drag_value_child_without_nudging_when_armed() {
    struct State {
        knob: f64,
        connected: Vec<TestSource>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State {
        knob: 0.5,
        connected: Vec::new(),
    });

    let mut build = |ui: &mut Ui| {
        let (src_el, _) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-lfo", "LFO 1"),
            TestSource::Lfo1,
        );

        let mut knob_val = state.borrow().knob;
        let _ = Cx::new(ui).run(
            "knob-cutoff",
            &DragValue::vertical().throw(100.0).default(0.5),
            &mut knob_val,
        );
        state.borrow_mut().knob = knob_val;
        let knob_el = block(48.0, 48.0)
            .control(A11y::new("Cutoff", "slider"))
            .id("knob-cutoff");

        let drop = mod_drop_target(ui, &t, "tgt-cutoff", knob_el, |_| true);
        if let Some(src) = drop.connected {
            state.borrow_mut().connected.push(src);
        }

        row([src_el, drop.el]).gap(24.0).pad(16.0)
    };

    let mut h = Host::sized((300.0, 140.0), &mut build);
    let src_pt = h.centre("src-lfo");
    let knob_pt = h.centre("knob-cutoff");

    // 1. Unarmed drag moves the wrapped DragValue child normally.
    h.press(knob_pt, &mut build);
    h.go(Vec2::new(knob_pt.x, knob_pt.y - 25.0), &mut build);
    h.release(Vec2::new(knob_pt.x, knob_pt.y - 25.0), &mut build);
    let after_drag = state.borrow().knob;
    assert!(
        (after_drag - 0.75).abs() < 1e-3,
        "unarmed drag should raise knob to 0.75, got {after_drag}"
    );

    // 2. Armed click connects source WITHOUT moving the wrapped knob.
    h.wait(1.0, &mut build);
    h.click(src_pt, &mut build);
    h.go(knob_pt, &mut build);
    h.click(knob_pt, &mut build);
    assert_eq!(state.borrow().connected, vec![TestSource::Lfo1]);
    assert!(
        (state.borrow().knob - after_drag).abs() < 1e-6,
        "armed click must not move wrapped knob (was {after_drag}, now {})",
        state.borrow().knob
    );
}

#[test]
fn mod_depth_badge_wheel_arrows_alt_click_and_zero_reset_never_poison_clicks() {
    #[derive(Default)]
    struct State {
        depth: f32,
        actions: Vec<ModBadgeAction>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State {
        depth: 0.5,
        actions: Vec::new(),
    });

    let mut build = |ui: &mut Ui| {
        let cur_depth = state.borrow().depth;
        let spec = ModDepthBadge::new("badge-reg", cur_depth).polarity(ModPolarity::Bipolar);
        let (el, act) = mod_depth_badge(ui, &t, &spec);
        let mut s = state.borrow_mut();
        match act {
            ModBadgeAction::SetDepth(d) | ModBadgeAction::CommitDepth(d) => s.depth = d,
            ModBadgeAction::None | ModBadgeAction::Inspect | ModBadgeAction::Remove => {}
        }
        if act != ModBadgeAction::None {
            s.actions.push(act);
        }
        row([el]).pad(24.0)
    };

    let mut h = Host::sized((200.0, 200.0), &mut build);
    let c = h.centre("badge-reg");

    // 1. Wheel adjustment followed immediately by single click -> Inspect works (no click poisoning).
    h.go(c, &mut build);
    state.borrow_mut().actions.clear();
    h.send(
        |i| i.wheel(Vec2::new(0.0, -120.0), Mods::default()),
        &mut build,
    );
    assert!(
        matches!(
            state.borrow().actions.as_slice(),
            [ModBadgeAction::CommitDepth(_)]
        ),
        "wheel should emit single CommitDepth, got {:?}",
        state.borrow().actions
    );
    state.borrow_mut().actions.clear();
    h.click(c, &mut build);
    assert_eq!(
        state.borrow().actions,
        vec![ModBadgeAction::Inspect],
        "single click right after wheel must fire Inspect"
    );

    // 2. Up-arrow key while focused followed by single click -> Inspect works.
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.key(Key::Up, "", &mut build);
    assert!(
        matches!(
            state.borrow().actions.as_slice(),
            [ModBadgeAction::CommitDepth(_)]
        ),
        "ArrowUp should emit single CommitDepth, got {:?}",
        state.borrow().actions
    );
    state.borrow_mut().actions.clear();
    h.click(c, &mut build);
    assert_eq!(
        state.borrow().actions,
        vec![ModBadgeAction::Inspect],
        "single click right after ArrowUp must fire Inspect"
    );

    // 3. Alt-click at non-zero depth resets to 0.0 with CommitDepth(0.0) and NO trailing Inspect.
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    h.send(|i| i.moved(c, alt), &mut build);
    h.send(|i| i.button(Button::Primary, true, c, alt), &mut build);
    h.send(|i| i.button(Button::Primary, false, c, alt), &mut build);
    h.send(|i| i.moved(c, Mods::default()), &mut build);
    assert!(approx(state.borrow().depth, 0.0));
    assert!(
        matches!(
            state.borrow().actions.as_slice(),
            [ModBadgeAction::CommitDepth(d)] if approx(*d, 0.0)
        ),
        "Alt-click at non-zero depth should emit only [CommitDepth(0.0)], got {:?}",
        state.borrow().actions
    );

    // 4. Alt-click at 0.0 depth emits NO actions (no no-op CommitDepth/SetDepth/Inspect).
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.send(|i| i.moved(c, alt), &mut build);
    h.send(|i| i.button(Button::Primary, true, c, alt), &mut build);
    h.send(|i| i.button(Button::Primary, false, c, alt), &mut build);
    h.send(|i| i.moved(c, Mods::default()), &mut build);
    assert!(
        state.borrow().actions.is_empty(),
        "Alt-click at 0.0 must be silent, got {:?}",
        state.borrow().actions
    );

    // 5. Double-click at 0.0 depth: click 1 inspects, click 2 emits nothing (no no-op CommitDepth/SetDepth/Inspect).
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.double_click("badge-reg", &mut build);
    assert_eq!(
        state.borrow().actions,
        vec![ModBadgeAction::Inspect],
        "double-click at 0.0 must emit only click 1's Inspect, got {:?}",
        state.borrow().actions
    );

    // 6. Alt-press then drag off badge and release outside must clear click guard for next click.
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.send(|i| i.moved(c, alt), &mut build);
    h.send(|i| i.button(Button::Primary, true, c, alt), &mut build);
    h.send(
        |i| i.moved(Vec2::new(180.0, 180.0), Mods::default()),
        &mut build,
    );
    h.send(
        |i| {
            i.button(
                Button::Primary,
                false,
                Vec2::new(180.0, 180.0),
                Mods::default(),
            )
        },
        &mut build,
    );
    h.wait(1.0, &mut build);
    state.borrow_mut().actions.clear();
    h.click(c, &mut build);
    assert_eq!(
        state.borrow().actions,
        vec![ModBadgeAction::Inspect],
        "click after Alt-press drag-off must not be swallowed"
    );
}

#[test]
fn mod_source_pill_empty_canvas_disarms_incompatible_stays_armed_and_self_drag_does_not_arm() {
    #[derive(Default)]
    struct State {
        src_actions: Vec<ModSourceAction>,
        active: Option<TestSource>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State::default());

    let mut build = |ui: &mut Ui| {
        let (lfo_el, act) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-lfo", "LFO 1"),
            TestSource::Lfo1,
        );
        if act != ModSourceAction::None {
            state.borrow_mut().src_actions.push(act);
        }

        // Incompatible target wrapping an unnamed block.
        let drop_unnamed = mod_drop_target(
            ui,
            &t,
            "tgt-incompat-plain",
            block(60.0, 28.0),
            |s: &TestSource| *s == TestSource::Env1,
        );
        // Incompatible target wrapping a named interactive child.
        let drop_named = mod_drop_target(
            ui,
            &t,
            "tgt-incompat-named",
            block(60.0, 28.0)
                .control(A11y::new("Other", "button"))
                .id("other-ctrl"),
            |s: &TestSource| *s == TestSource::Env1,
        );

        state.borrow_mut().active = active_mod_source::<TestSource>(ui);

        col([
            row([lfo_el]).pad(16.0),
            row([drop_unnamed.el, drop_named.el]).gap(12.0).pad(16.0),
        ])
        .gap(16.0)
    };

    let mut h = Host::sized((360.0, 240.0), &mut build);
    let lfo_pt = h.centre("src-lfo");
    let plain_pt = h.centre("tgt-incompat-plain");
    let named_pt = h.centre("tgt-incompat-named");
    let empty_pt = Vec2::new(340.0, 220.0);

    // 1. Arm LFO 1.
    h.click(lfo_pt, &mut build);
    assert_eq!(state.borrow().active, Some(TestSource::Lfo1));

    // 2. Clicking incompatible targets (unnamed OR named child) rejects WITHOUT disarming.
    h.click(plain_pt, &mut build);
    assert_eq!(
        state.borrow().active,
        Some(TestSource::Lfo1),
        "clicking incompatible unnamed drop target must not disarm"
    );
    h.click(named_pt, &mut build);
    assert_eq!(
        state.borrow().active,
        Some(TestSource::Lfo1),
        "clicking incompatible named drop target must not disarm"
    );

    // 3. Clicking empty canvas disarms cleanly and emits Cancelled.
    state.borrow_mut().src_actions.clear();
    h.click(empty_pt, &mut build);
    assert_eq!(state.borrow().active, None);
    assert_eq!(state.borrow().src_actions, vec![ModSourceAction::Cancelled]);

    // 4. Drag source pill past threshold and release back on same pill -> must NOT arm.
    h.wait(1.0, &mut build);
    state.borrow_mut().src_actions.clear();
    h.press(lfo_pt, &mut build);
    h.go(Vec2::new(lfo_pt.x + 60.0, lfo_pt.y), &mut build);
    h.go(lfo_pt, &mut build);
    h.release(lfo_pt, &mut build);
    assert_eq!(
        state.borrow().active,
        None,
        "drag-and-release back over same source pill must not arm"
    );
    assert!(
        !state.borrow().src_actions.contains(&ModSourceAction::Armed),
        "unexpected Armed after self-drop: {:?}",
        state.borrow().src_actions
    );
}

#[test]
fn mod_drop_target_built_before_source_pill_highlights_on_lift_and_connects() {
    #[derive(Default)]
    struct State {
        ready: bool,
        connected: Vec<TestSource>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State::default());

    let mut build = |ui: &mut Ui| {
        // Intentionally build drop target BEFORE source pill.
        let drop = mod_drop_target(ui, &t, "tgt-first", block(72.0, 28.0), |_| true);
        {
            let mut s = state.borrow_mut();
            s.ready = drop.ready;
            if let Some(src) = drop.connected {
                s.connected.push(src);
            }
        }
        let (src_el, _) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-second", "LFO 1"),
            TestSource::Lfo1,
        );
        col([drop.el, src_el]).gap(24.0).pad(16.0)
    };

    let mut h = Host::sized((260.0, 180.0), &mut build);
    let src_pt = h.centre("src-second");
    let tgt_pt = h.centre("tgt-first");

    h.press(src_pt, &mut build);
    // Move past threshold; lift runs after drop target and requests an immediate redraw frame.
    h.go(Vec2::new(src_pt.x, src_pt.y - 20.0), &mut build);
    // Simulate the requested redraw frame (zero pointer motion).
    h.wait(0.016, &mut build);
    assert!(
        state.borrow().ready,
        "reverse-order drop target must highlight after lift's requested frame"
    );

    h.go(tgt_pt, &mut build);
    h.release(tgt_pt, &mut build);
    assert_eq!(state.borrow().connected, vec![TestSource::Lfo1]);
}

#[test]
fn escape_cancels_open_drag_before_disarming_armed_mod_source() {
    struct State {
        knob: f64,
        active: Option<TestSource>,
    }
    let t = Tokens::studio();
    let state = RefCell::new(State {
        knob: 0.4,
        active: None,
    });

    let mut build = |ui: &mut Ui| {
        let (src_el, _) = mod_source_pill(
            ui,
            &t,
            &ModSourcePill::new("src-lfo", "LFO 1"),
            TestSource::Lfo1,
        );

        // Unrelated interactive knob wrapped inside an incompatible target so pressing it does
        // not trigger empty-canvas disarm.
        let mut knob_val = state.borrow().knob;
        let _ = Cx::new(ui).run(
            "knob-aux",
            &DragValue::vertical().throw(100.0).default(0.4),
            &mut knob_val,
        );
        state.borrow_mut().knob = knob_val;
        let knob_el = block(48.0, 48.0)
            .control(A11y::new("Aux", "slider"))
            .id("knob-aux");
        let drop_incompat = mod_drop_target(ui, &t, "tgt-aux", knob_el, |_: &TestSource| false);

        state.borrow_mut().active = active_mod_source::<TestSource>(ui);
        row([src_el, drop_incompat.el]).gap(24.0).pad(16.0)
    };

    let mut h = Host::sized((280.0, 140.0), &mut build);
    let src_pt = h.centre("src-lfo");
    let knob_pt = h.centre("knob-aux");

    // 1. Arm LFO 1.
    h.click(src_pt, &mut build);
    assert_eq!(state.borrow().active, Some(TestSource::Lfo1));

    // 2. Begin dragging the knob.
    h.press(knob_pt, &mut build);
    h.go(Vec2::new(knob_pt.x, knob_pt.y - 30.0), &mut build);
    assert!(state.borrow().knob > 0.65);

    // 3. First Escape cancels ONLY the open knob drag; LFO 1 stays armed (zero Escape cascade).
    h.key(Key::Escape, "", &mut build);
    assert!((state.borrow().knob - 0.4).abs() < 1e-4);
    assert_eq!(
        state.borrow().active,
        Some(TestSource::Lfo1),
        "first Escape must cancel the active drag without cascading into armed mod source"
    );

    // 4. Release drag, then second Escape disarms LFO 1.
    h.release(Vec2::new(knob_pt.x, knob_pt.y - 30.0), &mut build);
    h.key(Key::Escape, "", &mut build);
    assert_eq!(state.borrow().active, None);
}

#[test]
fn unipolar_badge_inline_escape_and_port_anchor_edge_cases() {
    // 1. Unipolar mod_depth_badge clamps to 0.0..=1.0 and resets to 0.0.
    let t = Tokens::studio();
    let uni_depth = RefCell::new(0.25_f32);
    let mut build_uni = |ui: &mut Ui| {
        let cur = *uni_depth.borrow();
        let spec = ModDepthBadge::new("uni-badge", cur).polarity(ModPolarity::Unipolar);
        let (el, act) = mod_depth_badge(ui, &t, &spec);
        if let ModBadgeAction::SetDepth(d) | ModBadgeAction::CommitDepth(d) = act {
            *uni_depth.borrow_mut() = d;
        }
        row([el]).pad(24.0)
    };
    let mut h = Host::sized((180.0, 180.0), &mut build_uni);
    let c = h.centre("uni-badge");
    // Drag down past zero -> clamps at 0.0.
    h.press(c, &mut build_uni);
    h.go(Vec2::new(c.x, c.y + 80.0), &mut build_uni);
    h.release(Vec2::new(c.x, c.y + 80.0), &mut build_uni);
    assert!(approx(*uni_depth.borrow(), 0.0));
    // Drag up 60 px (throw = 120 px) -> +0.50 unipolar depth.
    h.wait(1.0, &mut build_uni);
    h.press(c, &mut build_uni);
    h.go(Vec2::new(c.x, c.y - 60.0), &mut build_uni);
    h.release(Vec2::new(c.x, c.y - 60.0), &mut build_uni);
    assert!(approx(*uni_depth.borrow(), 0.50));
    // Double-click resets to 0.0.
    h.wait(1.0, &mut build_uni);
    h.double_click("uni-badge", &mut build_uni);
    assert!(approx(*uni_depth.borrow(), 0.0));

    // 2. inline_depth_bar Escape cancels and restores prior depth with single SetDepth.
    let row_depth = RefCell::new(0.25_f32);
    let row_actions: RefCell<Vec<ModInspectorAction>> = RefCell::new(Vec::new());
    let mut build_row = |ui: &mut Ui| {
        let spec = sample_row(9, *row_depth.borrow());
        let (el, acts) = mod_inspector_row_interactive(ui, &t, &spec);
        for a in &acts {
            if let ModInspectorAction::SetDepth(_, d) | ModInspectorAction::CommitDepth(_, d) = *a {
                *row_depth.borrow_mut() = d;
            }
        }
        row_actions.borrow_mut().extend(acts);
        row([el]).pad(12.0)
    };
    let mut hr = Host::sized((420.0, 120.0), &mut build_row);
    let bar_id = Id::of("mod-route-9").join("depth");
    let bar_rect = hr.bench.rect(&bar_id);
    let bar_c = hr.centre(&bar_id);
    hr.press(bar_c, &mut build_row);
    hr.go(
        Vec2::new(bar_c.x + bar_rect.w * 0.3, bar_c.y),
        &mut build_row,
    );
    assert!(*row_depth.borrow() > 0.7);
    row_actions.borrow_mut().clear();
    hr.key(Key::Escape, "", &mut build_row);
    hr.release(
        Vec2::new(bar_c.x + bar_rect.w * 0.3, bar_c.y),
        &mut build_row,
    );
    assert!(approx(*row_depth.borrow(), 0.25));
    assert!(
        matches!(
            row_actions.borrow().as_slice(),
            [ModInspectorAction::SetDepth(id, d)] if *id == ModRouteId::new(9) && approx(*d, 0.25)
        ),
        "inline_depth_bar Escape should emit single restore SetDepth, got {:?}",
        row_actions.borrow()
    );

    // 3. PortAnchor::{Left, Right} and zero-sized rects.
    let lr: RefCell<Option<(Point, Point)>> = RefCell::new(None);
    let zero_pts: RefCell<Option<(Point, Point)>> = RefCell::new(None);
    let mut build_ports = |ui: &mut Ui| {
        *lr.borrow_mut() = cable_endpoints_anchored(
            ui,
            "box",
            "left-p",
            PortAnchor::Right,
            "right-p",
            PortAnchor::Left,
        );
        *zero_pts.borrow_mut() = cable_endpoints_in(ui, "box", "zero-p", "right-p");
        row([
            block(40.0, 20.0).id("left-p"),
            block(0.0, 0.0).id("zero-p"),
            block(40.0, 20.0).id("right-p"),
        ])
        .gap(20.0)
        .id("box")
    };
    let mut hp = Host::sized((200.0, 80.0), &mut build_ports);
    hp.go(Vec2::new(1.0, 1.0), &mut build_ports);
    let (p0, p1) = lr.borrow().expect("Left/Right anchors resolve");
    assert!(approx(p0.x, 40.0) && approx(p0.y, 10.0));
    assert!(approx(p1.x, 80.0) && approx(p1.y, 10.0));
    let (z0, z1) = zero_pts
        .borrow()
        .expect("zero-sized rect resolves finitely");
    assert!(z0.x.is_finite() && z0.y.is_finite() && z1.x.is_finite() && z1.y.is_finite());
}

#[test]
fn release_frame_return_to_origin_emits_final_set_depth_and_plain_click_still_inspects() {
    let t = Tokens::studio();

    // 1. mod_depth_badge: dragging away and releasing back at origin on the release frame
    //    must emit a final SetDepth(origin) rather than dropping the restore on a no-op Commit,
    //    while a plain click without dragging still emits Inspect.
    let depth = RefCell::new(0.25_f32);
    let actions: RefCell<Vec<ModBadgeAction>> = RefCell::new(Vec::new());
    let mut build_badge = |ui: &mut Ui| {
        let spec = ModDepthBadge::new("ret-badge", *depth.borrow());
        let (el, act) = mod_depth_badge(ui, &t, &spec);
        if let ModBadgeAction::SetDepth(d) | ModBadgeAction::CommitDepth(d) = act {
            *depth.borrow_mut() = d;
        }
        if !matches!(act, ModBadgeAction::None) {
            actions.borrow_mut().push(act);
        }
        row([el]).pad(24.0)
    };
    let mut hb = Host::sized((180.0, 180.0), &mut build_badge);
    let c = hb.centre("ret-badge");

    hb.press(c, &mut build_badge);
    // Drag up 30 px (within 0..1 unclamped norm: 0.625 -> 0.875, depth 0.25 -> 0.75).
    hb.go(Vec2::new(c.x, c.y - 30.0), &mut build_badge);
    assert!(
        *depth.borrow() > 0.5,
        "drag away must move depth away from origin, got {}",
        *depth.borrow()
    );
    actions.borrow_mut().clear();
    hb.release(c, &mut build_badge);
    assert!(
        approx(*depth.borrow(), 0.25),
        "releasing back at origin must restore depth to 0.25, got {}",
        *depth.borrow()
    );
    assert!(
        matches!(
            actions.borrow().as_slice(),
            [ModBadgeAction::SetDepth(d)] if approx(*d, 0.25)
        ),
        "release-frame return-to-origin must emit final SetDepth(0.25), got {:?}",
        actions.borrow()
    );

    // Plain click (no drag movement) must still open Inspector.
    hb.wait(1.0, &mut build_badge);
    actions.borrow_mut().clear();
    hb.press(c, &mut build_badge);
    hb.release(c, &mut build_badge);
    assert!(
        matches!(actions.borrow().as_slice(), [ModBadgeAction::Inspect]),
        "plain click on badge must still emit Inspect, got {:?}",
        actions.borrow()
    );

    // 2. inline_depth_bar: same release-frame return-to-origin must emit final SetDepth(origin).
    let row_depth = RefCell::new(0.25_f32);
    let row_actions: RefCell<Vec<ModInspectorAction>> = RefCell::new(Vec::new());
    let mut build_row = |ui: &mut Ui| {
        let spec = sample_row(11, *row_depth.borrow());
        let (el, acts) = mod_inspector_row_interactive(ui, &t, &spec);
        for a in &acts {
            if let ModInspectorAction::SetDepth(_, d) | ModInspectorAction::CommitDepth(_, d) = *a {
                *row_depth.borrow_mut() = d;
            }
        }
        row_actions.borrow_mut().extend(acts);
        row([el]).pad(12.0)
    };
    let mut hr = Host::sized((420.0, 120.0), &mut build_row);
    let bar_id = Id::of("mod-route-11").join("depth");
    let bar_rect = hr.bench.rect(&bar_id);
    let bar_c = hr.centre(&bar_id);

    hr.press(bar_c, &mut build_row);
    // Drag right 15% of bar width (unclamped: stays below 1.0 so returning to bar_c hits exact origin).
    hr.go(
        Vec2::new(bar_c.x + bar_rect.w * 0.15, bar_c.y),
        &mut build_row,
    );
    assert!(
        *row_depth.borrow() > 0.45,
        "drag away on inline bar must advance depth, got {}",
        *row_depth.borrow()
    );
    row_actions.borrow_mut().clear();
    hr.release(bar_c, &mut build_row);
    assert!(
        approx(*row_depth.borrow(), 0.25),
        "releasing inline bar back at origin must restore depth to 0.25, got {}",
        *row_depth.borrow()
    );
    assert!(
        matches!(
            row_actions.borrow().as_slice(),
            [ModInspectorAction::SetDepth(id, d)] if *id == ModRouteId::new(11) && approx(*d, 0.25)
        ),
        "inline bar release-frame return-to-origin must emit SetDepth(0.25), got {:?}",
        row_actions.borrow()
    );
}
