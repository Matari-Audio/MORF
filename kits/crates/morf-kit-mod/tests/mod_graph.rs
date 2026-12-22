use morf::geometry::Point;
use morf::prelude::{Align, Input, Len, col, row, stack};
use morf_kit::testing::Bench;
use morf_kit::{Family, Tokens};
use morf_kit_mod::{
    AllowAllLegality, CablePreview, CableVisual, DepthRingSpec, FnLegality, ModEdit, ModEvent,
    ModGraphConfig, ModGraphState, ModPolarity, ModPortDesc, ModRoute, ModRouteDelta, ModRouteId,
    ModSourceId, ModTargetId, PortAnchor, PortBadgeSpec, PortHighlight, PortKind, cable_curve,
    cable_overlay, mod_depth_ring, mod_inspector, mod_port_badge, mod_reach_for_route,
    pie_arc_angles, ring_arc_angles, snap_target_port,
};

fn src(id: u64) -> ModSourceId {
    ModSourceId::new(id)
}

fn dst(id: u64) -> ModTargetId {
    ModTargetId::new(id)
}

fn pt(x: f32, y: f32) -> Point {
    Point::new(x, y)
}

#[test]
fn drag_connect_valid_creates_and_selects_route() {
    let mut state = ModGraphState::new();
    let legality = FnLegality(|s, t| s == src(1) && t == dst(10));
    let targets = vec![
        PortAnchor::new(dst(10), pt(200.0, 100.0)),
        PortAnchor::new(dst(20), pt(200.0, 180.0)),
    ];

    let begin = state.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(40.0, 100.0),
        },
        &legality,
    );
    assert_eq!(
        begin,
        Some(ModEdit::Begin {
            label: "Connect route"
        })
    );
    assert_eq!(state.source_highlight(src(1)), PortHighlight::SourceActive);
    assert_eq!(
        state.target_highlight(dst(10), &legality),
        PortHighlight::Compatible
    );
    assert_eq!(
        state.target_highlight(dst(20), &legality),
        PortHighlight::Incompatible
    );

    // Move within snap radius of legal target.
    state.handle_event(
        ModEvent::DragMove {
            pointer: pt(192.0, 106.0),
            targets,
        },
        &legality,
    );
    assert_eq!(
        state.target_highlight(dst(10), &legality),
        PortHighlight::CompatibleSnapped
    );
    assert_eq!(state.drag().and_then(|d| d.snapped_target), Some(dst(10)));

    let end = state.handle_event(ModEvent::EndDrag, &legality);
    let Some(ModEdit::Commit(ModRouteDelta::Connect { route })) = end else {
        panic!("expected Commit(Connect), got {end:?}");
    };
    assert_eq!(route.source, src(1));
    assert_eq!(route.target, dst(10));
    assert_eq!(state.routes().len(), 1);
    assert_eq!(state.selected(), Some(route.id));
    assert!(state.drag().is_none());
    assert!(state.audition().is_none());
}

#[test]
fn drag_connect_rejected_does_not_snap_or_create_route() {
    let mut state = ModGraphState::new();
    let legality = FnLegality(|s, t| !(s == src(1) && t == dst(99)));
    let targets = vec![PortAnchor::new(dst(99), pt(180.0, 90.0))];

    state.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(20.0, 90.0),
        },
        &legality,
    );
    state.handle_event(
        ModEvent::DragMove {
            pointer: pt(180.0, 90.0),
            targets,
        },
        &legality,
    );
    let drag = state.drag().expect("drag active");
    assert_eq!(drag.hovered_target, Some(dst(99)));
    assert_eq!(drag.snapped_target, None);
    assert!(!drag.compatible);
    assert_eq!(
        state.target_highlight(dst(99), &legality),
        PortHighlight::Incompatible
    );

    let end = state.handle_event(ModEvent::EndDrag, &legality);
    assert_eq!(end, Some(ModEdit::Cancel));
    assert!(state.routes().is_empty());
    assert!(state.drag().is_none());
}

#[test]
fn drag_connect_escape_cancel_leaves_routes_untouched() {
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let existing = ModRoute::new(
        ModRouteId::new(42),
        src(2),
        dst(7),
        0.35,
        ModPolarity::Bipolar,
    );
    state.insert_route(existing.clone());

    state.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(10.0, 10.0),
        },
        &legality,
    );
    state.handle_event(
        ModEvent::DragMove {
            pointer: pt(100.0, 10.0),
            targets: vec![PortAnchor::new(dst(3), pt(100.0, 10.0))],
        },
        &legality,
    );
    assert_eq!(state.drag().and_then(|d| d.snapped_target), Some(dst(3)));

    let cancel = state.handle_event(ModEvent::Cancel, &legality);
    assert_eq!(cancel, Some(ModEdit::Cancel));
    assert!(state.drag().is_none());
    assert_eq!(state.routes(), &[existing]);
}

#[test]
fn hover_audition_enter_leave_symmetry_and_cancel() {
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let r1 = ModRoute::new(
        ModRouteId::new(1),
        src(1),
        dst(10),
        0.4,
        ModPolarity::Unipolar,
    );
    let r2 = ModRoute::new(
        ModRouteId::new(2),
        src(2),
        dst(20),
        0.2,
        ModPolarity::Unipolar,
    );
    state.insert_route(r1);
    state.insert_route(r2);

    // Baseline is strictly zero.
    assert_eq!(state.audition_offset_for(ModRouteId::new(1), src(1)), 0.0);
    assert_eq!(state.audition_offset_for(ModRouteId::new(2), src(2)), 0.0);

    // Source hover affects matching route only.
    state.handle_event(
        ModEvent::HoverEnterSource {
            source: src(1),
            preview_offset: Some(0.25),
        },
        &legality,
    );
    assert!((state.audition_offset_for(ModRouteId::new(1), src(1)) - 0.25).abs() < 1e-6);
    assert_eq!(state.audition_offset_for(ModRouteId::new(2), src(2)), 0.0);

    // Leaving a different source must not clear the active audition.
    state.handle_event(ModEvent::HoverLeaveSource { source: src(2) }, &legality);
    assert!((state.audition_offset_for(ModRouteId::new(1), src(1)) - 0.25).abs() < 1e-6);

    // Leaving matching source restores exact zero.
    state.handle_event(ModEvent::HoverLeaveSource { source: src(1) }, &legality);
    assert!(state.audition().is_none());
    assert_eq!(state.audition_offset_for(ModRouteId::new(1), src(1)), 0.0);

    // Route hover + Cancel clears audition without emitting an unbalanced ModEdit::Cancel.
    state.handle_event(
        ModEvent::HoverEnterRoute {
            route: ModRouteId::new(2),
            preview_offset: Some(-0.1),
        },
        &legality,
    );
    assert!((state.audition_offset_for(ModRouteId::new(2), src(2)) + 0.1).abs() < 1e-6);
    assert_eq!(state.handle_event(ModEvent::Cancel, &legality), None);
    assert!(state.audition().is_none());
    assert_eq!(state.audition_offset_for(ModRouteId::new(2), src(2)), 0.0);
}

#[test]
fn depth_drag_shift_precision_polarity_toggle_and_cancel_rollback() {
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let id = ModRouteId::new(1);
    state.insert_route(ModRoute::new(
        id,
        src(1),
        dst(1),
        0.2,
        ModPolarity::Unipolar,
    ));

    // Normal drag upward by half throw (60px / 120px = +0.5).
    assert_eq!(
        state.handle_event(
            ModEvent::BeginDepthDrag {
                route: id,
                pointer_y: 200.0,
                shift: false,
            },
            &legality
        ),
        Some(ModEdit::Begin {
            label: "Adjust modulation depth"
        })
    );
    let preview = state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 140.0,
            shift: false,
        },
        &legality,
    );
    assert!(matches!(preview, Some(ModEdit::Preview(_))));
    let after_coarse = state.route(id).expect("route exists").depth;
    assert!((after_coarse - 0.7).abs() < 1e-5, "got {after_coarse}");

    // Engaging Shift mid-drag re-anchors smoothly without jumping, then scales by 0.1.
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 140.0,
            shift: true,
        },
        &legality,
    );
    let after_shift_anchor = state.route(id).expect("route exists").depth;
    assert!(
        (after_shift_anchor - after_coarse).abs() < 1e-5,
        "mid-drag Shift jumped: {after_coarse} -> {after_shift_anchor}"
    );
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 20.0, // 120px upward with Shift = +0.1
            shift: true,
        },
        &legality,
    );
    let after_fine = state.route(id).expect("route exists").depth;
    assert!(
        (after_fine - 0.8).abs() < 1e-5,
        "expected 0.8 after fine drag, got {after_fine}"
    );

    // Toggle polarity mid-drag must emit Preview (keeping bracket open) and not jump on same Y.
    let pol = state.handle_event(ModEvent::TogglePolarity { route: id }, &legality);
    assert!(matches!(
        pol,
        Some(ModEdit::Preview(ModRouteDelta::TogglePolarity {
            prev_polarity: ModPolarity::Unipolar,
            prev_depth,
            polarity: ModPolarity::Bipolar,
            ..
        })) if (prev_depth - 0.8).abs() < 1e-5
    ));
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 20.0,
            shift: true,
        },
        &legality,
    );
    let after_same_y = state.route(id).expect("route exists").depth;
    assert!(
        (after_same_y - after_fine).abs() < 1e-5,
        "mid-drag TogglePolarity jumped on same Y: {after_fine} -> {after_same_y}"
    );

    let cancel = state.handle_event(ModEvent::Cancel, &legality);
    assert_eq!(cancel, Some(ModEdit::Cancel));
    let rolled_back = state.route(id).expect("route exists");
    assert!((rolled_back.depth - 0.2).abs() < 1e-6);
    assert_eq!(rolled_back.polarity, ModPolarity::Unipolar);

    // Clean commit path + double-click reset + bipolar negative clamp on toggle back to unipolar.
    state.handle_event(ModEvent::TogglePolarity { route: id }, &legality);
    state.handle_event(
        ModEvent::BeginDepthDrag {
            route: id,
            pointer_y: 100.0,
            shift: false,
        },
        &legality,
    );
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 196.0, // down 96px => -0.8 delta from 0.2 => -0.6
            shift: false,
        },
        &legality,
    );
    let commit = state.handle_event(ModEvent::EndDepthDrag, &legality);
    assert!(matches!(
        commit,
        Some(ModEdit::Commit(ModRouteDelta::SetDepth {
            prev_depth,
            prev_polarity: ModPolarity::Bipolar,
            depth,
            polarity: ModPolarity::Bipolar,
            ..
        })) if (prev_depth - 0.2).abs() < 1e-5 && (depth + 0.6).abs() < 1e-5
    ));
    assert!((state.route(id).expect("route exists").depth + 0.6).abs() < 1e-5);

    // Switching Bipolar -> Unipolar records exact pre-clamp depth and clamps to 0.0.
    let clamp_pol = state.handle_event(ModEvent::TogglePolarity { route: id }, &legality);
    assert!(matches!(
        clamp_pol,
        Some(ModEdit::Commit(ModRouteDelta::TogglePolarity {
            prev_polarity: ModPolarity::Bipolar,
            prev_depth,
            polarity: ModPolarity::Unipolar,
            depth,
            ..
        })) if (prev_depth + 0.6).abs() < 1e-5 && depth == 0.0
    ));
    let r = state.route(id).expect("route exists");
    assert_eq!(r.polarity, ModPolarity::Unipolar);
    assert_eq!(r.depth, 0.0);

    // Double-click resets depth to caller default and preserves prev_depth.
    let dbl = state.handle_event(
        ModEvent::DoubleClickDepth {
            route: id,
            default_depth: 0.45,
        },
        &legality,
    );
    assert!(matches!(
        dbl,
        Some(ModEdit::Commit(ModRouteDelta::SetDepth {
            prev_depth,
            depth,
            ..
        })) if prev_depth == 0.0 && (depth - 0.45).abs() < 1e-6
    ));
    assert!((state.route(id).expect("route exists").depth - 0.45).abs() < 1e-6);
}

#[test]
fn depth_drag_initial_shift_audition_suppression_invalid_begin_and_double_click() {
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let id = ModRouteId::new(1);
    state.insert_route(ModRoute::new(
        id,
        src(1),
        dst(1),
        0.3,
        ModPolarity::Unipolar,
    ));

    // Holding Shift before BeginDepthDrag must apply fine scale to the very first move.
    state.handle_event(
        ModEvent::HoverEnterRoute {
            route: id,
            preview_offset: Some(0.25),
        },
        &legality,
    );
    assert!(state.audition().is_some());
    state.handle_event(
        ModEvent::BeginDepthDrag {
            route: id,
            pointer_y: 200.0,
            shift: true,
        },
        &legality,
    );
    assert!(
        state.audition().is_none(),
        "BeginDepthDrag must clear audition"
    );
    state.handle_event(
        ModEvent::HoverEnterSource {
            source: src(1),
            preview_offset: Some(0.2),
        },
        &legality,
    );
    assert!(
        state.audition().is_none(),
        "HoverEnter must be ignored during active depth_drag"
    );
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 80.0, // 120px up with Shift held from start => +0.1
            shift: true,
        },
        &legality,
    );
    let after_first_fine = state.route(id).expect("route").depth;
    assert!(
        (after_first_fine - 0.4).abs() < 1e-5,
        "initial Shift swallowed first move: expected 0.4, got {after_first_fine}"
    );
    let rows = state.inspector_rows(&[], &[]);
    assert!(
        (rows[0].depth - 0.4).abs() < 1e-5,
        "inspector must show true dragged depth without audition offset"
    );

    // DoubleClickDepth during an active depth drag rolls back first and records pre-drag depth.
    let dbl = state.handle_event(
        ModEvent::DoubleClickDepth {
            route: id,
            default_depth: 0.5,
        },
        &legality,
    );
    assert!(state.depth_drag().is_none());
    assert!(matches!(
        dbl,
        Some(ModEdit::Commit(ModRouteDelta::SetDepth {
            prev_depth,
            prev_polarity: ModPolarity::Unipolar,
            depth,
            ..
        })) if (prev_depth - 0.3).abs() < 1e-5 && (depth - 0.5).abs() < 1e-5
    ));

    // Invalid BeginDepthDrag must NOT cancel an in-flight cable drag.
    state.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(0.0, 0.0),
        },
        &legality,
    );
    let invalid = state.handle_event(
        ModEvent::BeginDepthDrag {
            route: ModRouteId::new(999),
            pointer_y: 50.0,
            shift: false,
        },
        &legality,
    );
    assert_eq!(invalid, None);
    assert!(
        state.drag().is_some(),
        "invalid BeginDepthDrag must preserve active cable drag"
    );
}

#[test]
fn duplicate_route_policy_disallow_and_allow() {
    let legality = AllowAllLegality;
    let targets = vec![PortAnchor::new(dst(10), pt(180.0, 80.0))];
    let existing = ModRoute::new(
        ModRouteId::new(7),
        src(1),
        dst(10),
        0.35,
        ModPolarity::Unipolar,
    );

    // Default (allow_duplicate_routes = false): rejected on hover, re-selects existing on release.
    let mut strict = ModGraphState::new();
    strict.insert_route(existing.clone());
    strict.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(10.0, 80.0),
        },
        &legality,
    );
    strict.handle_event(
        ModEvent::DragMove {
            pointer: pt(180.0, 80.0),
            targets: targets.clone(),
        },
        &legality,
    );
    assert_eq!(
        strict.target_highlight(dst(10), &legality),
        PortHighlight::Incompatible
    );
    assert_eq!(strict.drag().and_then(|d| d.snapped_target), None);
    assert_eq!(
        strict.handle_event(ModEvent::EndDrag, &legality),
        Some(ModEdit::Cancel)
    );
    assert_eq!(strict.routes().len(), 1);
    assert_eq!(strict.selected(), Some(existing.id));

    // Opt-in (allow_duplicate_routes = true): creates a second parallel route.
    let mut multi = ModGraphState::with_config(ModGraphConfig {
        allow_duplicate_routes: true,
        ..ModGraphConfig::default()
    });
    multi.insert_route(existing);
    multi.handle_event(
        ModEvent::BeginDrag {
            source: src(1),
            origin: pt(10.0, 80.0),
        },
        &legality,
    );
    multi.handle_event(
        ModEvent::DragMove {
            pointer: pt(180.0, 80.0),
            targets,
        },
        &legality,
    );
    assert_eq!(
        multi.target_highlight(dst(10), &legality),
        PortHighlight::CompatibleSnapped
    );
    let end = multi.handle_event(ModEvent::EndDrag, &legality);
    assert!(matches!(
        end,
        Some(ModEdit::Commit(ModRouteDelta::Connect { .. }))
    ));
    assert_eq!(multi.routes().len(), 2);
}

#[test]
fn solo_bypass_delete_and_inspector_projection() {
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let r1 = ModRouteId::new(1);
    let r2 = ModRouteId::new(2);
    state.insert_route(ModRoute::new(
        r1,
        src(1),
        dst(10),
        0.5,
        ModPolarity::Unipolar,
    ));
    state.insert_route(ModRoute::new(
        r2,
        src(2),
        dst(20),
        0.3,
        ModPolarity::Bipolar,
    ));

    state.handle_event(ModEvent::ToggleSolo { route: r1 }, &legality);
    assert!(state.any_solo());
    assert!(state.route(r1).expect("r1").is_audible(state.any_solo()));
    assert!(!state.route(r2).expect("r2").is_audible(state.any_solo()));

    state.handle_event(ModEvent::ToggleBypass { route: r1 }, &legality);
    assert!(!state.route(r1).expect("r1").is_audible(state.any_solo()));
    assert_eq!(
        state
            .route(r1)
            .expect("r1")
            .effective_depth(0.2, state.any_solo()),
        0.0
    );

    let sources = vec![
        ModPortDesc::new(src(1), "Source A", Some(0)),
        ModPortDesc::new(src(2), "Source B", Some(1)),
    ];
    let targets = vec![
        ModPortDesc::new(dst(10), "Target X", None),
        ModPortDesc::new(dst(20), "Target Y", None),
    ];
    let rows = state.inspector_rows(&sources, &targets);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].source_label, "Source A");
    assert_eq!(rows[0].target_label, "Target X");
    assert_eq!(rows[0].depth_text, "50%");
    assert_eq!(rows[1].depth_text, "+30%");

    // Delete selected route clears selection and audition cleanly.
    state.handle_event(ModEvent::SelectRoute(Some(r1)), &legality);
    state.handle_event(
        ModEvent::HoverEnterRoute {
            route: r1,
            preview_offset: Some(0.1),
        },
        &legality,
    );
    let del = state.handle_event(ModEvent::DeleteRoute { route: r1 }, &legality);
    assert!(matches!(
        del,
        Some(ModEdit::Commit(ModRouteDelta::Delete { removed }))
            if removed.id == r1 && removed.source == src(1) && removed.target == dst(10) && removed.bypassed
    ));
    assert!(state.selected().is_none());
    assert!(state.audition().is_none());
    assert_eq!(state.routes().len(), 1);
}

#[test]
fn bezier_cable_geometry_finite_bounds_and_distance_oracle() {
    let cases = [
        (pt(0.0, 0.0), pt(240.0, 120.0)),
        (pt(240.0, 120.0), pt(0.0, 0.0)),
        (pt(50.0, 50.0), pt(50.0, 50.0)),
        (pt(50.0, 0.0), pt(50.0, 300.0)),
        (pt(-10_000.0, 5_000.0), pt(10_000.0, -5_000.0)),
        (pt(f32::NAN, 10.0), pt(20.0, f32::INFINITY)),
    ];

    for (from, to) in cases {
        let curve = cable_curve(from, to);
        assert!(curve.is_finite(), "curve not finite for {from:?} -> {to:?}");
        let bounds = curve.bounds();
        assert!(
            bounds.x.is_finite()
                && bounds.y.is_finite()
                && bounds.w.is_finite()
                && bounds.h.is_finite()
                && bounds.w >= 0.0
                && bounds.h >= 0.0,
            "invalid bounds {bounds:?} for {from:?} -> {to:?}"
        );
        // Every sampled point must lie inside the convex-hull bounding box.
        for i in 0..=32 {
            let t = i as f32 / 32.0;
            let p = curve.eval(t);
            assert!(p.x.is_finite() && p.y.is_finite());
            assert!(
                p.x >= bounds.x - 1e-3
                    && p.x <= bounds.x + bounds.w + 1e-3
                    && p.y >= bounds.y - 1e-3
                    && p.y <= bounds.y + bounds.h + 1e-3,
                "sample {p:?} escaped bounds {bounds:?}"
            );
        }
        assert!((curve.eval(0.0).x - curve.p0.x).abs() < 1e-4);
        assert!((curve.eval(1.0).y - curve.p3.y).abs() < 1e-4);
    }

    let c = cable_curve(pt(0.0, 0.0), pt(200.0, 100.0));
    let mid = c.eval(0.5);
    assert!(c.distance_to_point(mid, 32) < 1.0);
    assert!(c.distance_to_point(pt(100.0, 500.0), 32) > 350.0);

    // Deterministic snap tie-break picks smaller ModTargetId.
    let tied = [
        PortAnchor::new(dst(9), pt(10.0, 0.0)),
        PortAnchor::new(dst(3), pt(-10.0, 0.0)),
    ];
    assert_eq!(snap_target_port(pt(0.0, 0.0), &tied, 12.0), Some(dst(3)));
}

#[test]
fn pie_and_ring_angles_and_mod_reach_bridge() {
    assert_eq!(pie_arc_angles(0.5, 0.0, ModPolarity::Unipolar), None);
    assert_eq!(pie_arc_angles(0.5, f32::NAN, ModPolarity::Bipolar), None);
    assert_eq!(ring_arc_angles(0.0, ModPolarity::Unipolar), None);
    assert_eq!(ring_arc_angles(f32::INFINITY, ModPolarity::Bipolar), None);

    let (_, bi_sweep) = pie_arc_angles(0.5, 0.2, ModPolarity::Bipolar).expect("bipolar arc");
    let (_, uni_sweep) = pie_arc_angles(0.5, 0.2, ModPolarity::Unipolar).expect("unipolar arc");
    assert!((bi_sweep - 2.0 * uni_sweep).abs() < 1e-4);

    let (_, neg_ring) = ring_arc_angles(-0.5, ModPolarity::Bipolar).expect("neg ring");
    assert!(neg_ring < 0.0);

    let t = Tokens::studio();
    let route = ModRoute::new(
        ModRouteId::new(1),
        src(1),
        dst(1),
        0.25,
        ModPolarity::Bipolar,
    );
    let reach = mod_reach_for_route(&t, &route, Some(0), 0.5, Some(0.6), 0.0, false);
    assert_eq!(reach.bounds(), Some((0.25, 0.75)));
    assert_eq!(reach.live, Some(0.6));
}

#[test]
fn reentrant_begin_depth_drag_rolls_back_before_snapshotting_start_values() {
    let mut state = ModGraphState::new();
    let id = ModRouteId::new(1);
    state.insert_route(ModRoute::new(
        id,
        src(1),
        dst(1),
        0.2,
        ModPolarity::Unipolar,
    ));
    let allow = AllowAllLegality;

    state.handle_event(
        ModEvent::BeginDepthDrag {
            route: id,
            pointer_y: 100.0,
            shift: false,
        },
        &allow,
    );
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 40.0,
            shift: false,
        },
        &allow,
    );
    state.handle_event(ModEvent::TogglePolarity { route: id }, &allow);
    assert!((state.route(id).unwrap().depth - 0.7).abs() < 1e-4);
    assert_eq!(state.route(id).unwrap().polarity, ModPolarity::Bipolar);

    // Re-entrant BeginDepthDrag on the same route (e.g., dropped pointer-up) must
    // restore committed (0.2, Unipolar) BEFORE snapshotting start_depth/start_polarity.
    state.handle_event(
        ModEvent::BeginDepthDrag {
            route: id,
            pointer_y: 100.0,
            shift: false,
        },
        &allow,
    );
    assert!((state.route(id).unwrap().depth - 0.2).abs() < 1e-6);
    assert_eq!(state.route(id).unwrap().polarity, ModPolarity::Unipolar);

    // Moving at the same Y must not jump back to discarded preview 0.7.
    state.handle_event(
        ModEvent::DepthDragMove {
            pointer_y: 100.0,
            shift: false,
        },
        &allow,
    );
    assert!((state.route(id).unwrap().depth - 0.2).abs() < 1e-6);

    // Cancelling must keep committed (0.2, Unipolar), never the discarded preview.
    assert_eq!(
        state.handle_event(ModEvent::Cancel, &allow),
        Some(ModEdit::Cancel)
    );
    assert!((state.route(id).unwrap().depth - 0.2).abs() < 1e-6);
    assert_eq!(state.route(id).unwrap().polarity, ModPolarity::Unipolar);
}

#[test]
fn visual_primitives_render_in_studio_and_graphite_families() {
    for family in [Family::Studio, Family::Graphite] {
        let t = Tokens::for_family(family);
        let mut bench = Bench::new((480.0, 280.0));
        let mut state = ModGraphState::new();
        state.insert_route(ModRoute::new(
            ModRouteId::new(1),
            src(1),
            dst(1),
            0.45,
            ModPolarity::Bipolar,
        ));
        let sources = [ModPortDesc::new(src(1), "LFO", Some(0))];
        let targets = [ModPortDesc::new(dst(1), "Level", None)];
        let rows = state.inspector_rows(&sources, &targets);

        bench.frame(Input::default(), &mut |ui| {
            let (src_badge, _) = mod_port_badge(
                ui,
                &t,
                "src-1",
                "LFO",
                PortBadgeSpec {
                    kind: PortKind::Source,
                    highlight: PortHighlight::SourceActive,
                    accent_slot: Some(0),
                    connected_count: 1,
                },
            );
            let (dst_badge, _) = mod_port_badge(
                ui,
                &t,
                "dst-1",
                "Level",
                PortBadgeSpec {
                    kind: PortKind::Target,
                    highlight: PortHighlight::CompatibleSnapped,
                    accent_slot: Some(0),
                    connected_count: 1,
                },
            );
            let ring = mod_depth_ring(
                ui,
                &t,
                "ring-1",
                DepthRingSpec {
                    live_value: Some(0.65),
                    auditioning: true,
                    accent_slot: Some(0),
                    ..DepthRingSpec::knob(&t, 0.5, 0.45, ModPolarity::Bipolar)
                },
            );
            let (insp, _) = mod_inspector(ui, &t, &rows);
            let cables = [CableVisual {
                id: ModRouteId::new(1),
                from: pt(80.0, 32.0),
                to: pt(260.0, 32.0),
                accent_slot: Some(0),
                selected: true,
                auditioning: false,
                audible: true,
            }];
            let preview = Some(CablePreview {
                from: pt(80.0, 32.0),
                to: pt(240.0, 120.0),
                compatible: true,
                snapped: true,
                accent_slot: Some(1),
            });
            let content = col([
                row([src_badge, ring, dst_badge])
                    .gap(t.space.l)
                    .align(Align::Center),
                insp,
            ])
            .gap(t.space.m)
            .pad(t.space.m)
            .w(Len::Fill)
            .h(Len::Fill);
            stack([content, cable_overlay(&t, &cables, preview)])
                .w(Len::Fill)
                .h(Len::Fill)
        });

        assert!(bench.rect("src-1").w > 0.0);
        assert!(bench.rect("dst-1").w > 0.0);
        assert!(bench.rect("ring-1").w > 0.0);
        let px = bench.render(1.0);
        assert!(px.data().iter().any(|&b| b != 0));
    }
}

#[test]
fn route_shaping_add_multiply_and_remap_evaluation_and_events() {
    use morf_kit_mod::{ModInspectorAction, ModMode, ModRemap};

    // ModRemap identity, range mapping, inverted output, exponential curve, and hostile inputs.
    let id_remap = ModRemap::identity();
    assert!(id_remap.is_identity());
    assert!((id_remap.eval(0.0) - 0.0).abs() < 1e-6);
    assert!((id_remap.eval(0.5) - 0.5).abs() < 1e-6);
    assert!((id_remap.eval(1.0) - 1.0).abs() < 1e-6);

    let window = ModRemap::new(0.2, 0.8, 0.0, 1.0, 0.0);
    assert!(!window.is_identity());
    assert!((window.eval(0.0) - 0.0).abs() < 1e-6);
    assert!((window.eval(0.2) - 0.0).abs() < 1e-6);
    assert!((window.eval(0.5) - 0.5).abs() < 1e-5);
    assert!((window.eval(0.8) - 1.0).abs() < 1e-6);
    assert!((window.eval(1.0) - 1.0).abs() < 1e-6);

    // Inverted output range + curvature shaping.
    let inv = ModRemap::new(0.0, 1.0, 1.0, 0.0, 0.0);
    assert!((inv.eval(0.0) - 1.0).abs() < 1e-6);
    assert!((inv.eval(0.25) - 0.75).abs() < 1e-5);
    assert!((inv.eval(1.0) - 0.0).abs() < 1e-6);

    let exp_curve = ModRemap::identity().with_curve(0.75);
    let log_curve = ModRemap::identity().with_curve(-0.75);
    assert!(exp_curve.eval(0.5) < 0.5);
    assert!(log_curve.eval(0.5) > 0.5);
    assert!((exp_curve.eval(0.0) - 0.0).abs() < 1e-6);
    assert!((exp_curve.eval(1.0) - 1.0).abs() < 1e-6);

    // Non-finite and degenerate bounds stay finite and safe.
    assert!(window.eval(f32::NAN).is_finite());
    let deg = ModRemap::new(0.5, 0.5, 0.25, 0.75, f32::NAN);
    assert!((deg.eval(0.5) - 0.25).abs() < 1e-6);

    // ModMode::Add vs ModMode::Multiply evaluation on ModRoute.
    let add_route = ModRoute::new(
        ModRouteId::new(1),
        src(1),
        dst(1),
        0.5,
        ModPolarity::Unipolar,
    );
    assert!((add_route.apply(0.3, 0.5, 0.0, false) - 0.55).abs() < 1e-5);

    let mul_uni = add_route.clone().with_mode(ModMode::Multiply);
    // depth = 0.5, source = 0.0 -> factor = 0.5 -> 0.8 * 0.5 = 0.4
    assert!((mul_uni.apply(0.8, 0.0, 0.0, false) - 0.4).abs() < 1e-5);
    // depth = 0.5, source = 1.0 -> factor = 1.0 -> 0.8
    assert!((mul_uni.apply(0.8, 1.0, 0.0, false) - 0.8).abs() < 1e-5);
    let reach_mul = mul_uni.to_mod_reach(0.8, None, 0.0, false);
    assert!((reach_mul.lo - 0.4).abs() < 1e-5);
    assert!((reach_mul.hi - 0.8).abs() < 1e-5);

    // Bipolar Multiply: source = 0 is identity, +1 boosts, -1 attenuates.
    let mul_bi = ModRoute::new(
        ModRouteId::new(2),
        src(1),
        dst(2),
        0.5,
        ModPolarity::Bipolar,
    )
    .with_mode(ModMode::Multiply);
    assert!((mul_bi.apply(0.6, 0.0, 0.0, false) - 0.6).abs() < 1e-5);
    assert!((mul_bi.apply(0.6, 1.0, 0.0, false) - 0.9).abs() < 1e-5);
    assert!((mul_bi.apply(0.6, -1.0, 0.0, false) - 0.3).abs() < 1e-5);

    // Remap combined with Add route.
    let remapped = add_route.with_remap(Some(ModRemap::new(0.0, 1.0, 0.2, 0.8, 0.0)));
    assert!((remapped.apply(0.1, 0.0, 0.0, false) - 0.2).abs() < 1e-5);
    assert!((remapped.apply(0.1, 1.0, 0.0, false) - 0.5).abs() < 1e-5);

    // ModGraphState handles ToggleMode, SetMode, SetRemap, ClearRemap and projects to inspector.
    let mut state = ModGraphState::new();
    let legality = AllowAllLegality;
    let r1 = ModRouteId::new(10);
    state.insert_route(ModRoute::new(
        r1,
        src(1),
        dst(1),
        0.5,
        ModPolarity::Unipolar,
    ));

    let toggle_edit = state.handle_event(ModEvent::ToggleMode { route: r1 }, &legality);
    assert!(matches!(
        toggle_edit,
        Some(ModEdit::Commit(ModRouteDelta::SetMode {
            route,
            prev_mode: ModMode::Add,
            mode: ModMode::Multiply,
        })) if route == r1
    ));
    assert_eq!(state.route(r1).unwrap().mode, ModMode::Multiply);

    let set_remap = state.handle_event(
        ModEvent::SetRemap {
            route: r1,
            remap: Some(window),
        },
        &legality,
    );
    assert!(matches!(
        set_remap,
        Some(ModEdit::Commit(ModRouteDelta::SetRemap {
            route,
            prev_remap: None,
            remap: Some(_),
        })) if route == r1
    ));

    let rows = state.inspector_rows(&[], &[]);
    assert_eq!(rows[0].mode, ModMode::Multiply);
    assert!(rows[0].has_remap);
    assert_eq!(rows[0].remap, Some(window));

    // Clicking mode & remap chips in mod_inspector emits ToggleMode and EditRemap.
    let t = Tokens::default();
    let mut bench = Bench::new((520.0, 120.0));
    let mut actions = Vec::new();
    bench.frame(Input::default(), &mut |ui| {
        let (el, acts) = mod_inspector(ui, &t, &rows);
        actions = acts;
        el
    });
    let mode_pos = morf_kit::testing::centre(bench.rect("mod-route-10-mode"));
    bench.click(mode_pos, &mut |ui| {
        let (el, acts) = mod_inspector(ui, &t, &rows);
        actions = acts;
        el
    });
    assert!(actions.contains(&ModInspectorAction::ToggleMode(r1)));

    let remap_pos = morf_kit::testing::centre(bench.rect("mod-route-10-remap"));
    bench.click(remap_pos, &mut |ui| {
        let (el, acts) = mod_inspector(ui, &t, &rows);
        actions = acts;
        el
    });
    assert!(actions.contains(&ModInspectorAction::EditRemap(r1)));

    // ClearRemap clears the remap cleanly.
    let cleared = state.handle_event(ModEvent::ClearRemap { route: r1 }, &legality);
    assert!(matches!(
        cleared,
        Some(ModEdit::Commit(ModRouteDelta::SetRemap {
            route,
            prev_remap: Some(_),
            remap: None,
        })) if route == r1
    ));
    assert!(state.route(r1).unwrap().remap.is_none());
}
