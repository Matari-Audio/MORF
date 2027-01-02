//! Recorded gesture-trace and property-based oracle tests for `morf-kit-curve`.

use morf::geometry::{Point, Rect};
use morf::prelude::Mods;
use morf_kit_curve::{
    BrushShape, CurveAction, CurveConstraints, CurveModel, CurveParseError, CurveState, CurveTool,
    GestureInput, GridSpec, Knot, PlotView, SegmentMode, bend_at, bend_to_tension, douglas_peucker,
    shape, tension_to_bend, unshape,
};

const RECT: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 400.0,
    h: 220.0,
};

fn px(state: &CurveState, model: &CurveModel, x: f32, y: f32) -> Point {
    state
        .view
        .to_px(x, y, RECT, model.constraints().y_range, state.ruler_height)
}

fn ramp(constraints: CurveConstraints) -> CurveModel {
    let ends = [0.0, 1.0].map(|x| Knot::new(x, constraints.lerp_y(x), SegmentMode::Linear));
    CurveModel::new(ends.to_vec(), constraints)
}

fn idle() -> GestureInput {
    GestureInput::default()
}

fn press_at(pos: Point, mods: Mods) -> GestureInput {
    GestureInput {
        pos: Some(pos),
        hovered: true,
        primary_down: true,
        primary_pressed: true,
        mods,
        ..idle()
    }
}

fn move_held(pos: Point, mods: Mods) -> GestureInput {
    GestureInput {
        pos: Some(pos),
        hovered: true,
        primary_down: true,
        mods,
        ..idle()
    }
}

fn release_at(pos: Point, mods: Mods) -> GestureInput {
    GestureInput {
        pos: Some(pos),
        hovered: true,
        primary_released: true,
        mods,
        ..idle()
    }
}

fn dbl_click(pos: Point, mods: Mods) -> GestureInput {
    GestureInput {
        pos: Some(pos),
        hovered: true,
        primary_down: true,
        primary_pressed: true,
        double_click: true,
        mods,
        ..idle()
    }
}

fn assert_invariants(model: &CurveModel, step_label: &str) {
    let c = model.constraints();
    let knots = model.knots();
    assert!(
        knots.len() >= c.min_knots.max(2),
        "{step_label}: too few knots ({})",
        knots.len()
    );
    assert!(
        knots.len() <= c.max_knots.max(2),
        "{step_label}: too many knots ({})",
        knots.len()
    );
    let (lo, hi) = c.y_bounds();
    for (i, k) in knots.iter().enumerate() {
        assert!(
            k.x.is_finite() && (0.0..=1.0).contains(&k.x),
            "{step_label}: bad x[{i}]={}",
            k.x
        );
        assert!(
            k.y.is_finite() && k.y >= lo - 1e-5 && k.y <= hi + 1e-5,
            "{step_label}: bad y[{i}]={}",
            k.y
        );
        assert!(
            k.tension.is_finite() && (-1.0..=1.0).contains(&k.tension),
            "{step_label}: bad tension[{i}]"
        );
        assert!(k.skew.is_finite(), "{step_label}: non-finite skew[{i}]");
        if c.monotonic_x && i > 0 {
            assert!(
                k.x >= knots[i - 1].x,
                "{step_label}: monotonic_x violated at {i}: {} < {}",
                k.x,
                knots[i - 1].x
            );
        }
    }
    if c.pinned_endpoints {
        assert!(
            (knots[0].x - 0.0).abs() < 1e-5,
            "{step_label}: first knot unpinned"
        );
        assert!(
            (knots[knots.len() - 1].x - 1.0).abs() < 1e-5,
            "{step_label}: last knot unpinned"
        );
    }
    if c.linked_loop_endpoints {
        assert!(
            (knots[0].y - knots[knots.len() - 1].y).abs() < 1e-5,
            "{step_label}: linked endpoints diverged: {} vs {}",
            knots[0].y,
            knots[knots.len() - 1].y
        );
    }
    for s in 0..=32 {
        let x = s as f32 / 32.0;
        let y = model.eval(x);
        assert!(
            y.is_finite() && y >= lo - 1e-4 && y <= hi + 1e-4,
            "{step_label}: eval({x})={y}"
        );
    }
}

#[test]
fn viewport_round_trip_and_cursor_zoom() {
    let mut view = PlotView::default();
    let y_range = [-1.0, 1.0];
    let ruler_h = 20.0;
    for &(x, y) in &[
        (0.0, -1.0),
        (0.25, -0.3),
        (0.5, 0.0),
        (0.8, 0.75),
        (1.0, 1.0),
    ] {
        let p = view.to_px(x, y, RECT, y_range, ruler_h);
        let back = view.from_px(p, RECT, y_range, ruler_h);
        assert!(
            (back[0] - x).abs() < 1e-4,
            "x mismatch: {back:?} vs ({x}, {y})"
        );
        assert!(
            (back[1] - y).abs() < 1e-4,
            "y mismatch: {back:?} vs ({x}, {y})"
        );
    }

    let anchor_x = 0.35;
    let px_before = view.to_px(anchor_x, 0.0, RECT, y_range, ruler_h).x;
    view.zoom_x(anchor_x, 0.5);
    let px_after = view.to_px(anchor_x, 0.0, RECT, y_range, ruler_h).x;
    assert!(
        (px_before - px_after).abs() < 1e-3,
        "zoom must keep anchor pinned"
    );
}

#[test]
fn shaping_math_round_trips() {
    for &b in &[-0.95, -0.5, -0.1, 0.0, 0.1, 0.5, 0.95] {
        for &u in &[0.1, 0.3, 0.5, 0.7, 0.9] {
            let y = shape(u, b);
            let back = unshape(y, b);
            // Forward residual always holds even where f32 saturates at extreme steepness.
            assert!(
                (shape(back, b) - y).abs() < 1e-5,
                "forward residual failed for u={u}, b={b}: y={y}, back={back}"
            );
            if y > 1e-4 && y < 1.0 - 1e-4 {
                assert!((back - u).abs() < 1e-4, "unshape(shape({u}, {b})) = {back}");
            }
        }
        let tau = bend_to_tension(b);
        let b2 = tension_to_bend(tau);
        assert!(
            (b2 - b).abs() < 1e-4,
            "tension round-trip failed for {b}: {b2}"
        );
    }
    let solved = bend_at(0.5, 0.25);
    assert!((shape(0.5, solved) - 0.25).abs() < 1e-3);
}

#[test]
fn knot_add_drag_and_delete_trace() {
    let mut state = CurveState::new();
    state.grid = GridSpec::visual_only(8, 4);
    let mut model = ramp(CurveConstraints::envelope());
    assert_eq!(model.len(), 2);

    // Double-click ground to insert a middle knot (Preview until release).
    let target = px(&state, &model, 0.5, 0.8);
    let act = state.process_input(&mut model, RECT, &dbl_click(target, Mods::default()));
    assert!(matches!(act, CurveAction::Preview(ref e) if e.label == "Add knot"));
    assert_eq!(model.len(), 3);
    assert!((model.knots()[1].x - 0.5).abs() < 0.02);
    assert!((model.knots()[1].y - 0.8).abs() < 0.02);

    // Continue dragging the newly inserted knot to (0.3, 0.2) and release: single Commit.
    let drag_to = px(&state, &model, 0.3, 0.2);
    let _ = state.process_input(&mut model, RECT, &move_held(drag_to, Mods::default()));
    let act = state.process_input(&mut model, RECT, &release_at(drag_to, Mods::default()));
    assert!(
        matches!(act, CurveAction::Commit(ref e) if e.label == "Add knot" && e.before.len() == 2)
    );
    assert!((model.knots()[1].x - 0.3).abs() < 0.02);
    assert!((model.knots()[1].y - 0.2).abs() < 0.02);

    // Double-click the knot to delete it.
    let knot_pos = px(&state, &model, model.knots()[1].x, model.knots()[1].y);
    let act = state.process_input(&mut model, RECT, &dbl_click(knot_pos, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Delete knot"));
    assert_eq!(model.len(), 2);
}

#[test]
fn double_click_pinned_endpoint_resets_y_to_neutral_and_emits_commit() {
    // 1. Bipolar [-1, 1] with pinned endpoints: double-click resets left and right endpoints to 0.0.
    let mut state = CurveState::new();
    state.grid = GridSpec::visual_only(8, 4);
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.8, SegmentMode::Linear),
            Knot::new(0.5, 0.3, SegmentMode::Linear),
            Knot::new(1.0, -0.6, SegmentMode::Linear),
        ],
        CurveConstraints::bipolar(),
    );

    let left_pos = px(&state, &model, 0.0, 0.8);
    let act = state.process_input(&mut model, RECT, &dbl_click(left_pos, Mods::default()));
    assert!(
        matches!(act, CurveAction::Commit(ref e) if e.label == "Reset endpoint" && (e.before.knots()[0].y - 0.8).abs() < 1e-5 && e.after.knots()[0].y.abs() < 1e-5),
        "double-clicking pinned start knot must reset y to 0.0 and commit: got {act:?}"
    );
    assert_eq!(model.len(), 3, "pinned endpoint must not be deleted");
    assert_eq!(model.knots()[0].x, 0.0);
    assert!(model.knots()[0].y.abs() < 1e-6);
    assert_invariants(&model, "after left endpoint reset");
    let _ = state.process_input(&mut model, RECT, &release_at(left_pos, Mods::default()));

    // Double-clicking an already-neutral endpoint is a clean no-op (no duplicate undo entry).
    let left_neutral = px(&state, &model, 0.0, 0.0);
    let act = state.process_input(&mut model, RECT, &dbl_click(left_neutral, Mods::default()));
    assert!(
        matches!(act, CurveAction::None),
        "double-clicking already-neutral endpoint must not emit spurious commit: got {act:?}"
    );
    let _ = state.process_input(&mut model, RECT, &release_at(left_neutral, Mods::default()));

    // Right endpoint resets to 0.0 too.
    let right_pos = px(&state, &model, 1.0, -0.6);
    let act = state.process_input(&mut model, RECT, &dbl_click(right_pos, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Reset endpoint"));
    assert_eq!(model.knots()[2].x, 1.0);
    assert!(model.knots()[2].y.abs() < 1e-6);
    assert_invariants(&model, "after right endpoint reset");
    let _ = state.process_input(&mut model, RECT, &release_at(right_pos, Mods::default()));

    // 2. Custom y_range [0.25, 1.0]: clamps default 0.0 to 0.25.
    let mut custom_c = CurveConstraints::envelope();
    custom_c.y_range = [0.25, 1.0];
    let mut clamped_model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.9, SegmentMode::Linear),
            Knot::new(1.0, 0.7, SegmentMode::Linear),
        ],
        custom_c,
    );
    let pos = px(&state, &clamped_model, 0.0, 0.9);
    let act = state.process_input(&mut clamped_model, RECT, &dbl_click(pos, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Reset endpoint"));
    assert!((clamped_model.knots()[0].y - 0.25).abs() < 1e-6);
    assert_invariants(&clamped_model, "after clamped custom range reset");
    let _ = state.process_input(&mut clamped_model, RECT, &release_at(pos, Mods::default()));

    // 3. Custom endpoint_default_y override + linked_loop_endpoints synchronization.
    state.endpoint_default_y = Some(0.5);
    let mut loop_model = CurveModel::new(
        vec![
            Knot::new(0.0, -0.7, SegmentMode::Linear),
            Knot::new(0.5, 0.2, SegmentMode::Linear),
            Knot::new(1.0, -0.7, SegmentMode::Linear),
        ],
        CurveConstraints::loop_bipolar(),
    );
    let pos = px(&state, &loop_model, 0.0, -0.7);
    let act = state.process_input(&mut loop_model, RECT, &dbl_click(pos, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Reset endpoint"));
    assert!((loop_model.knots()[0].y - 0.5).abs() < 1e-6);
    assert!((loop_model.knots()[2].y - 0.5).abs() < 1e-6);
    assert_invariants(&loop_model, "after linked loop endpoint reset");
    let _ = state.process_input(&mut loop_model, RECT, &release_at(pos, Mods::default()));

    // 4. Unpinned 2-knot curve (pinned_endpoints = false, min_knots = 2): double-click must NOT
    // silently reset unpinned endpoints when remove() declines due to min_knots.
    state.endpoint_default_y = None;
    let mut unpinned_c = CurveConstraints::bipolar();
    unpinned_c.pinned_endpoints = false;
    unpinned_c.min_knots = 2;
    let mut unpinned = CurveModel::new(
        vec![
            Knot::new(0.2, 0.75, SegmentMode::Linear),
            Knot::new(0.8, -0.5, SegmentMode::Linear),
        ],
        unpinned_c,
    );
    let p0 = px(&state, &unpinned, 0.2, 0.75);
    let act0 = state.process_input(&mut unpinned, RECT, &dbl_click(p0, Mods::default()));
    assert!(
        matches!(act0, CurveAction::None),
        "unpinned curve at min_knots must not reset knot 0 on double-click: got {act0:?}"
    );
    assert!((unpinned.knots()[0].y - 0.75).abs() < 1e-6);
    let _ = state.process_input(&mut unpinned, RECT, &release_at(p0, Mods::default()));

    let p1 = px(&state, &unpinned, 0.8, -0.5);
    let act1 = state.process_input(&mut unpinned, RECT, &dbl_click(p1, Mods::default()));
    assert!(
        matches!(act1, CurveAction::None),
        "unpinned curve at min_knots must not reset knot 1 on double-click: got {act1:?}"
    );
    assert!((unpinned.knots()[1].y - (-0.5)).abs() < 1e-6);
}

#[test]
fn escape_cancel_restores_exact_pre_drag_model() {
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Smooth),
            Knot::new(0.5, 0.7, SegmentMode::Smooth),
            Knot::new(1.0, 0.1, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let original = model.clone();
    let mut state = CurveState::new();
    state.grid = GridSpec::visual_only(8, 4);

    // 1. Knot drag -> Escape.
    let start = px(&state, &model, 0.5, 0.7);
    let drag_to = px(&state, &model, 0.8, 0.1);
    state.process_input(&mut model, RECT, &press_at(start, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(drag_to, Mods::default()));
    assert_ne!(model, original, "live drag must mutate before cancel");
    let cancel = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            escape: true,
            ..idle()
        },
    );
    assert!(matches!(cancel, CurveAction::Cancel { .. }));
    assert_eq!(model, original, "knot drag cancel must restore exact model");

    // 2. Segment bend -> Escape.
    let seg_pt = px(&state, &model, 0.25, model.eval(0.25));
    state.process_input(&mut model, RECT, &press_at(seg_pt, Mods::default()));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(seg_pt.x, seg_pt.y + 60.0), Mods::default()),
    );
    assert_ne!(model, original);
    let cancel = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            escape: true,
            ..idle()
        },
    );
    assert!(matches!(cancel, CurveAction::Cancel { .. }));
    assert_eq!(
        model, original,
        "segment bend cancel must restore exact model"
    );

    // 3. Pen stroke -> Escape.
    state.tool = CurveTool::Pen;
    let p1 = px(&state, &model, 0.1, 0.2);
    let p2 = px(&state, &model, 0.4, 0.9);
    let p3 = px(&state, &model, 0.7, 0.1);
    state.process_input(&mut model, RECT, &press_at(p1, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(p2, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(p3, Mods::default()));
    assert_ne!(model, original);
    let cancel = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            escape: true,
            ..idle()
        },
    );
    assert!(matches!(cancel, CurveAction::Cancel { .. }));
    assert_eq!(
        model, original,
        "pen stroke cancel must restore exact model"
    );
}

#[test]
fn marquee_multi_select_and_group_drag() {
    let mut state = CurveState::new();
    state.grid = GridSpec::visual_only(8, 4);
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.1, SegmentMode::Linear),
            Knot::new(0.3, 0.4, SegmentMode::Linear),
            Knot::new(0.5, 0.6, SegmentMode::Linear),
            Knot::new(0.8, 0.3, SegmentMode::Linear),
            Knot::new(1.0, 0.1, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let dx_before = model.knots()[2].x - model.knots()[1].x;

    // Box-select interior knots 1 and 2.
    let p0 = px(&state, &model, 0.22, 0.85);
    let p1 = px(&state, &model, 0.58, 0.25);
    state.process_input(&mut model, RECT, &press_at(p0, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(p1, Mods::default()));
    assert!(state.marquee.is_some());
    assert_eq!(state.selected, vec![1, 2]);
    state.process_input(&mut model, RECT, &release_at(p1, Mods::default()));
    assert!(state.marquee.is_none());

    // Drag selected group by (+0.1, +0.2) preserving exact spacing.
    let anchor = px(&state, &model, 0.3, 0.4);
    let dest = px(&state, &model, 0.4, 0.6);
    state.process_input(&mut model, RECT, &press_at(anchor, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(dest, Mods::default()));
    let act = state.process_input(&mut model, RECT, &release_at(dest, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(_)));
    let dx_after = model.knots()[2].x - model.knots()[1].x;
    assert!(
        (dx_after - dx_before).abs() < 1e-3,
        "group drag must preserve spacing"
    );
    assert!(model.knots()[1].x > 0.35 && model.knots()[2].x > 0.55);
    assert_invariants(&model, "marquee group drag");
}

#[test]
fn segment_bend_skew_and_straighten() {
    let mut state = CurveState::new();
    let mut model = ramp(CurveConstraints::envelope());

    // 1. Pure vertical drag (dx = 0, dy = 40) bends curve while keeping skew dead-centered at 0.0.
    let mid = px(&state, &model, 0.5, 0.5);
    state.process_input(&mut model, RECT, &press_at(mid, Mods::default()));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(mid.x, mid.y + 40.0), Mods::default()),
    );
    let act = state.process_input(
        &mut model,
        RECT,
        &release_at(Point::new(mid.x, mid.y + 40.0), Mods::default()),
    );
    assert!(matches!(act, CurveAction::Commit(_)));
    assert!(
        model.knots()[0].tension.abs() > 0.05,
        "pure vertical drag must bend: got {}",
        model.knots()[0].tension
    );
    assert_eq!(
        model.knots()[0].skew,
        0.0,
        "pure vertical drag must keep skew at 0.0"
    );

    // Double-click segment to straighten both tension and skew.
    let seg_now = px(&state, &model, 0.5, model.eval(0.5));
    let act = state.process_input(&mut model, RECT, &dbl_click(seg_now, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Straighten segment"));
    assert_eq!(model.knots()[0].tension, 0.0);
    assert_eq!(model.knots()[0].skew, 0.0);
    state.process_input(&mut model, RECT, &release_at(seg_now, Mods::default()));

    // 2. Direct 2D diagonal drag (dx = 50, dy = 20) updates BOTH bend and skew without Cmd/Alt.
    let mid = px(&state, &model, 0.5, 0.5);
    state.process_input(&mut model, RECT, &press_at(mid, Mods::default()));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(mid.x + 50.0, mid.y + 20.0), Mods::default()),
    );
    let act = state.process_input(
        &mut model,
        RECT,
        &release_at(Point::new(mid.x + 50.0, mid.y + 20.0), Mods::default()),
    );
    assert!(matches!(act, CurveAction::Commit(_)));
    assert!(
        model.knots()[0].tension.abs() > 0.03,
        "direct 2D drag must bend: got {}",
        model.knots()[0].tension
    );
    assert!(
        model.knots()[0].skew.abs() > 0.03,
        "direct 2D drag must skew without modifier: got {}",
        model.knots()[0].skew
    );
    let bend_after_2d = model.knots()[0].tension;
    let skew_after_2d = model.knots()[0].skew;

    // 3. Cmd/Ctrl/Alt drag acts as pure-skew-lock (locks bend, moves skew cleanly).
    let seg_now = px(&state, &model, 0.5, model.eval(0.5));
    let cmd = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..Mods::default()
    };
    state.process_input(&mut model, RECT, &press_at(seg_now, cmd));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(seg_now.x - 60.0, seg_now.y + 80.0), cmd),
    );
    let act = state.process_input(
        &mut model,
        RECT,
        &release_at(Point::new(seg_now.x - 60.0, seg_now.y + 80.0), cmd),
    );
    assert!(matches!(act, CurveAction::Commit(_)));
    assert!(
        (model.knots()[0].tension - bend_after_2d).abs() < 1e-5,
        "Ctrl skew-lock must preserve bend: before={bend_after_2d}, after={}",
        model.knots()[0].tension
    );
    assert!(
        (model.knots()[0].skew - skew_after_2d).abs() > 0.04,
        "Ctrl skew-lock must skew cleanly: before={skew_after_2d}, after={}",
        model.knots()[0].skew
    );

    // 4. Double-click resets both bend and skew to 0.0.
    let seg_now = px(&state, &model, 0.5, model.eval(0.5));
    let act = state.process_input(&mut model, RECT, &dbl_click(seg_now, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Straighten segment"));
    assert_eq!(model.knots()[0].tension, 0.0);
    assert_eq!(model.knots()[0].skew, 0.0);
    state.process_input(&mut model, RECT, &release_at(seg_now, Mods::default()));

    // 5. Shift on a slanted segment scales bend & skew to fine-precision (0.25x).
    let mid = px(&state, &model, 0.5, 0.5);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    state.process_input(&mut model, RECT, &press_at(mid, shift));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(mid.x + 50.0, mid.y + 40.0), shift),
    );
    let act = state.process_input(
        &mut model,
        RECT,
        &release_at(Point::new(mid.x + 50.0, mid.y + 40.0), shift),
    );
    assert!(matches!(act, CurveAction::Commit(_)));
    let fine_skew = model.knots()[0].skew;
    assert!(
        fine_skew < -0.004 && fine_skew > -0.02,
        "Shift fine-precision skew (dragging right 50px on 400px seg) expected ~-0.0083, got {fine_skew}"
    );
    // 6. 1:1 cursor tracking across a wide viewport (1000x500): dragging UP 60 px moves the curve
    //    at the grabbed x UP by ~60 px (never racing 3-4x ahead of the cursor).
    let wide = Rect {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 500.0,
    };
    let mut wide_model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Smooth),
            Knot::new(1.0, 1.0, SegmentMode::Smooth),
        ],
        CurveConstraints::envelope(),
    );
    let mut wide_state = CurveState::new();
    let p_mid = wide_state
        .view
        .to_px(0.5, 0.5, wide, [0.0, 1.0], wide_state.ruler_height);
    wide_state.process_input(&mut wide_model, wide, &press_at(p_mid, Mods::default()));
    wide_state.process_input(
        &mut wide_model,
        wide,
        &move_held(Point::new(p_mid.x, p_mid.y - 60.0), Mods::default()),
    );
    let after_y_px = wide_state.view.to_px(
        0.5,
        wide_model.eval(0.5),
        wide,
        [0.0, 1.0],
        wide_state.ruler_height,
    );
    assert!(
        (after_y_px.y - (p_mid.y - 60.0)).abs() < 2.0,
        "vertical drag must track cursor 1:1: want y={}, got y={}",
        p_mid.y - 60.0,
        after_y_px.y
    );
    wide_state.process_input(
        &mut wide_model,
        wide,
        &release_at(Point::new(p_mid.x, p_mid.y - 60.0), Mods::default()),
    );
    // Horizontal skew drag +80 px right (70 px after 10 px deadzone) on 1000 px segment moves
    // visual midpoint u_half = shape(0.5, skew) by +0.07 (70 px), NOT 3x further.
    let mut skew_model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Smooth),
            Knot::new(1.0, 1.0, SegmentMode::Smooth),
        ],
        CurveConstraints::envelope(),
    );
    let mut skew_state = CurveState::new();
    skew_state.process_input(&mut skew_model, wide, &press_at(p_mid, Mods::default()));
    skew_state.process_input(
        &mut skew_model,
        wide,
        &move_held(Point::new(p_mid.x + 80.0, p_mid.y), Mods::default()),
    );
    skew_state.process_input(
        &mut skew_model,
        wide,
        &release_at(Point::new(p_mid.x + 80.0, p_mid.y), Mods::default()),
    );
    let u_half = shape(0.5, skew_model.knots()[0].skew);
    assert!(
        (u_half - 0.57).abs() < 0.01,
        "horizontal skew drag must track cursor 1:1 across wide segment: want u_half~0.57, got {u_half}"
    );
}

#[test]
fn segment_drag_horizontal_and_vertical_visual_directions_match_pointer() {
    let cmd = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..Mods::default()
    };

    for (label, y0, y1) in [("rising", 0.0_f32, 1.0_f32), ("falling", 1.0_f32, 0.0_f32)] {
        let rising = y1 > y0;

        // 1. Direct 2D drag RIGHT (dx > 0, dy = 0) shifts the curve midpoint RIGHT:
        //    eval(0.5) moves toward a.y (rising: < 0.5, falling: > 0.5).
        for (mode_name, mods, dx) in [
            ("2D right", Mods::default(), 60.0_f32),
            ("2D left", Mods::default(), -60.0_f32),
            ("Cmd/Ctrl skew-lock right", cmd, 60.0_f32),
            ("Cmd/Ctrl skew-lock left", cmd, -60.0_f32),
        ] {
            let mut model = CurveModel::new(
                vec![
                    Knot::new(0.0, y0, SegmentMode::Smooth),
                    Knot::new(1.0, y1, SegmentMode::Smooth),
                ],
                CurveConstraints::envelope(),
            );
            let mut state = CurveState::new();
            let mid = px(&state, &model, 0.5, 0.5);
            state.process_input(&mut model, RECT, &press_at(mid, mods));
            state.process_input(
                &mut model,
                RECT,
                &move_held(Point::new(mid.x + dx, mid.y), mods),
            );
            state.process_input(
                &mut model,
                RECT,
                &release_at(Point::new(mid.x + dx, mid.y), mods),
            );
            let y_mid = model.eval(0.5);
            let drag_right = dx > 0.0;
            if drag_right {
                assert!(
                    model.knots()[0].skew < -0.03,
                    "{label} {mode_name}: dragging right must produce negative skew, got {}",
                    model.knots()[0].skew
                );
                if rising {
                    assert!(
                        y_mid < 0.45,
                        "{label} {mode_name}: rising curve shifted right must have eval(0.5) < 0.45, got {y_mid}"
                    );
                } else {
                    assert!(
                        y_mid > 0.55,
                        "{label} {mode_name}: falling curve shifted right must have eval(0.5) > 0.55, got {y_mid}"
                    );
                }
            } else {
                assert!(
                    model.knots()[0].skew > 0.03,
                    "{label} {mode_name}: dragging left must produce positive skew, got {}",
                    model.knots()[0].skew
                );
                if rising {
                    assert!(
                        y_mid > 0.55,
                        "{label} {mode_name}: rising curve shifted left must have eval(0.5) > 0.55, got {y_mid}"
                    );
                } else {
                    assert!(
                        y_mid < 0.45,
                        "{label} {mode_name}: falling curve shifted left must have eval(0.5) < 0.45, got {y_mid}"
                    );
                }
            }
        }

        // 2. Vertical drag UP (dy < 0 in screen coords) bows curve UP (eval(0.5) > 0.5);
        //    vertical drag DOWN (dy > 0) bows curve DOWN (eval(0.5) < 0.5), for BOTH rising and falling.
        for (dir_name, dy, expect_above) in [("up", -50.0_f32, true), ("down", 50.0_f32, false)] {
            let mut model = CurveModel::new(
                vec![
                    Knot::new(0.0, y0, SegmentMode::Smooth),
                    Knot::new(1.0, y1, SegmentMode::Smooth),
                ],
                CurveConstraints::envelope(),
            );
            let mut state = CurveState::new();
            let mid = px(&state, &model, 0.5, 0.5);
            state.process_input(&mut model, RECT, &press_at(mid, Mods::default()));
            state.process_input(
                &mut model,
                RECT,
                &move_held(Point::new(mid.x, mid.y + dy), Mods::default()),
            );
            state.process_input(
                &mut model,
                RECT,
                &release_at(Point::new(mid.x, mid.y + dy), Mods::default()),
            );
            let y_mid = model.eval(0.5);
            if expect_above {
                assert!(
                    y_mid > 0.55,
                    "{label} drag {dir_name}: curve must bow UP (eval(0.5) > 0.55), got {y_mid}"
                );
            } else {
                assert!(
                    y_mid < 0.45,
                    "{label} drag {dir_name}: curve must bow DOWN (eval(0.5) < 0.45), got {y_mid}"
                );
            }
        }
    }
}

#[test]
fn spline_mode_evaluates_horizontal_skew_monotonically() {
    let base = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Spline),
            Knot::new(1.0, 1.0, SegmentMode::Spline),
        ],
        CurveConstraints::envelope(),
    );
    let mut skewed = base.clone();
    assert!(skewed.set_skew(0, 0.4));
    assert!(
        (skewed.eval(0.5) - base.eval(0.5)).abs() > 0.05,
        "spline mode must reflect horizontal skew at midpoint"
    );
    assert_invariants(&skewed, "skewed spline");
}

#[test]
fn freehand_pen_simplifies_with_douglas_peucker() {
    let mut collinear: Vec<[f32; 2]> = (0..=40)
        .map(|i| {
            let x = i as f32 / 40.0;
            [x, 0.1 + 0.8 * x]
        })
        .collect();
    assert_eq!(douglas_peucker(&collinear, 0.01).len(), 2);

    // Add a sharp corner peak in the middle — DP must keep it.
    collinear[20][1] = 0.95;
    let kept = douglas_peucker(&collinear, 0.02);
    assert!(kept.len() >= 3 && kept.len() < collinear.len());

    // End-to-end Pen gesture.
    let mut state = CurveState::new();
    state.tool = CurveTool::Pen;
    let mut model = ramp(CurveConstraints::envelope());
    let pts = [
        (0.1, 0.1),
        (0.2, 0.2),
        (0.3, 0.3),
        (0.4, 0.9),
        (0.5, 0.85),
        (0.6, 0.2),
        (0.7, 0.2),
    ];
    let px_pts: Vec<Point> = pts.iter().map(|&(x, y)| px(&state, &model, x, y)).collect();
    state.process_input(&mut model, RECT, &press_at(px_pts[0], Mods::default()));
    for &p in &px_pts[1..] {
        state.process_input(&mut model, RECT, &move_held(p, Mods::default()));
    }
    let last_p = *px_pts.last().expect("non-empty stroke");
    let act = state.process_input(&mut model, RECT, &release_at(last_p, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Draw curve"));
    // Pinned endpoints at 0.0 and 1.0 remain; collinear samples inside the stroke collapse.
    assert!(
        model.len() < pts.len() + 2,
        "expected simplification: {} vs {}",
        model.len(),
        pts.len() + 2
    );
    assert!(model.eval(0.4) > 0.7);
    assert_invariants(&model, "pen stroke");
}

#[test]
fn a_dragged_knot_snaps_to_the_grid() {
    let mut state = CurveState::new();
    state.grid = GridSpec {
        x_divs: 4,
        y_divs: 4,
        snap_x: true,
        snap_y: true,
    };
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Linear),
            Knot::new(0.5, 0.5, SegmentMode::Linear),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );

    let start = px(&state, &model, 0.5, 0.5);
    let near = px(&state, &model, 0.29, 0.71);
    state.process_input(&mut model, RECT, &press_at(start, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(near, Mods::default()));
    state.process_input(&mut model, RECT, &release_at(near, Mods::default()));
    assert!((model.knots()[1].x - 0.25).abs() < 1e-4);
    assert!((model.knots()[1].y - 0.75).abs() < 1e-4);
}

#[test]
fn linked_loop_endpoints_stay_synchronized() {
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::SCurve),
            Knot::new(0.5, 0.8, SegmentMode::SCurve),
            Knot::new(1.0, -0.5, SegmentMode::Linear),
        ],
        CurveConstraints::loop_bipolar(),
    );
    assert!((model.knots()[0].y - model.knots()[2].y).abs() < 1e-5);
    model.move_knot(0, 0.1, -0.7);
    assert_eq!(model.knots()[0].x, 0.0, "pinned start");
    assert!((model.knots()[2].y - -0.7).abs() < 1e-5);
    model.move_knot(2, 0.9, 0.45);
    assert_eq!(model.knots()[2].x, 1.0, "pinned end");
    assert!((model.knots()[0].y - 0.45).abs() < 1e-5);
    assert_invariants(&model, "linked loop endpoints");
}

#[test]
fn copy_paste_round_trip_and_parse_errors() {
    let model = CurveModel::new(
        vec![
            Knot::new(0.0, -0.5, SegmentMode::Smooth)
                .with_tension(0.4)
                .with_skew(-0.2),
            Knot::new(0.35, 0.9, SegmentMode::SCurve).with_tension(-0.3),
            Knot::new(0.7, -0.2, SegmentMode::Hold),
            Knot::new(1.0, 0.4, SegmentMode::Linear),
        ],
        CurveConstraints::bipolar(),
    );
    let text = model.to_clipboard_text();
    let dst = CurveModel::from_clipboard_text(&text, CurveConstraints::bipolar()).expect("valid");
    for (a, b) in model.knots().iter().zip(dst.knots().iter()) {
        assert!((a.x - b.x).abs() < 1e-5);
        assert!((a.y - b.y).abs() < 1e-5);
        assert!((a.tension - b.tension).abs() < 1e-5);
        assert!((a.skew - b.skew).abs() < 1e-5);
        assert_eq!(a.mode, b.mode);
    }

    assert_eq!(
        CurveModel::from_clipboard_text("bad", CurveConstraints::bipolar()),
        Err(CurveParseError::MissingHeader)
    );
    assert_eq!(
        CurveModel::from_clipboard_text(
            "morf-curve-v1\n0.0 0.0 0.0 0.0 linear\n",
            CurveConstraints::bipolar()
        ),
        Err(CurveParseError::TooFewKnots)
    );
    assert_eq!(
        CurveModel::from_clipboard_text(
            "morf-curve-v1\n0.0 0.0 0.0 0.0 bogus\n1.0 1.0 0.0 0.0 linear\n",
            CurveConstraints::bipolar()
        ),
        Err(CurveParseError::InvalidMode)
    );
}

#[test]
fn move_group_rightward_past_spacing_preserves_distance() {
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Linear),
            Knot::new(0.2, 0.4, SegmentMode::Linear),
            Knot::new(0.3, 0.6, SegmentMode::Linear),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let base = model.knots().to_vec();
    let spacing = base[2].x - base[1].x;
    assert!(model.move_group(&base, &[2, 1, 1], 0.25, 0.0));
    assert!((model.knots()[1].x - 0.45).abs() < 1e-5);
    assert!((model.knots()[2].x - 0.55).abs() < 1e-5);
    assert!(((model.knots()[2].x - model.knots()[1].x) - spacing).abs() < 1e-5);
    assert!(!model.move_group(&base, &[1, 2], f32::NAN, 0.0));
    assert_invariants(&model, "move_group rightward");
}

#[test]
fn invert_reflects_curved_segments_accurately() {
    let orig = CurveModel::new(
        vec![
            Knot::new(0.0, 0.1, SegmentMode::Smooth)
                .with_tension(0.55)
                .with_skew(0.2),
            Knot::new(0.5, 0.9, SegmentMode::SCurve).with_tension(-0.4),
            Knot::new(1.0, 0.2, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let mut inv = orig.clone();
    inv.invert();
    for i in 0..=40 {
        let x = i as f32 / 40.0;
        let expected = 1.0 - orig.eval(x);
        assert!(
            (inv.eval(x) - expected).abs() < 1e-4,
            "invert mismatch at x={x}: got {}, expected {expected}",
            inv.eval(x)
        );
    }
}

#[test]
fn escape_cancel_latches_ignore_and_restores_pan_and_marquee() {
    let mut state = CurveState::new();
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Linear),
            Knot::new(0.4, 0.5, SegmentMode::Linear),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let orig = model.clone();

    // 1. Escape while LMB still held must latch Grab::Ignore so next held frame doesn't re-grab.
    let k1 = px(&state, &model, 0.4, 0.5);
    let far = px(&state, &model, 0.8, 0.1);
    state.process_input(&mut model, RECT, &press_at(k1, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(far, Mods::default()));
    let act = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(far),
            hovered: true,
            primary_down: true,
            escape: true,
            ..idle()
        },
    );
    assert!(matches!(act, CurveAction::Cancel { .. }));
    assert_eq!(model, orig);
    assert!(
        state.is_dragging(),
        "Grab::Ignore stays latched until LMB release"
    );
    let act2 = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(far),
            hovered: true,
            primary_down: true,
            primary_pressed: true,
            ..idle()
        },
    );
    assert!(matches!(act2, CurveAction::None));
    assert!(
        state.marquee.is_none(),
        "Grab::Ignore must not be overwritten by primary_pressed into marquee"
    );
    assert_eq!(
        model, orig,
        "must not re-trigger drag while LMB remains held"
    );
    state.process_input(&mut model, RECT, &release_at(far, Mods::default()));
    assert!(!state.is_dragging());

    // 2. Middle-button pan/zoom Escape restores exact prior view even when zoomed in,
    //    and subsequent MMB release (which MORF reports as middle_clicked) must NOT reset view.
    state.view.x = [0.2, 0.8];
    state.view.y = [0.1, 0.9];
    let base_view = state.view;
    state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(Point::new(100.0, 100.0)),
            hovered: true,
            middle_down: true,
            ..idle()
        },
    );
    state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(Point::new(140.0, 40.0)),
            hovered: true,
            middle_down: true,
            ..idle()
        },
    );
    assert_ne!(state.view, base_view);
    state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(Point::new(140.0, 40.0)),
            hovered: true,
            middle_down: true,
            escape: true,
            ..idle()
        },
    );
    assert_eq!(state.view, base_view);
    state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(Point::new(140.0, 40.0)),
            hovered: true,
            middle_down: false,
            middle_clicked: true,
            ..idle()
        },
    );
    assert_eq!(
        state.view, base_view,
        "MMB release after Escape must not trigger view.reset()"
    );

    // 3. Marquee Escape restores prior selection.
    state.selected = vec![1];
    let m0 = px(&state, &model, 0.7, 0.8);
    let m1 = px(&state, &model, 0.9, 0.2);
    state.process_input(&mut model, RECT, &press_at(m0, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(m1, Mods::default()));
    state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            escape: true,
            ..idle()
        },
    );
    assert_eq!(state.selected, vec![1]);
}

#[test]
fn hostile_clipboard_and_non_finite_inputs_are_rejected() {
    let c = CurveConstraints {
        max_knots: 4,
        ..CurveConstraints::envelope()
    };
    assert_eq!(
        CurveModel::from_clipboard_text(
            "morf-curve-v1\nNaN 0.0 0.0 0.0 linear\n1.0 1.0 0.0 0.0 linear\n",
            c
        ),
        Err(CurveParseError::InvalidKnotLine(2))
    );
    assert_eq!(
        CurveModel::from_clipboard_text(
            "morf-curve-v1\n0.0 inf 0.0 0.0 linear\n1.0 1.0 0.0 0.0 linear\n",
            c
        ),
        Err(CurveParseError::InvalidKnotLine(2))
    );
    let too_many = "morf-curve-v1\n\
        0.0 0.0 0.0 0.0 linear\n\
        0.2 0.2 0.0 0.0 linear\n\
        0.4 0.4 0.0 0.0 linear\n\
        0.6 0.6 0.0 0.0 linear\n\
        1.0 1.0 0.0 0.0 linear\n";
    assert_eq!(
        CurveModel::from_clipboard_text(too_many, c),
        Err(CurveParseError::TooManyKnots)
    );

    let mut m = ramp(c);
    assert!(m.insert(f32::NAN, Some(0.5), SegmentMode::Linear).is_none());
    assert!(!m.move_knot(0, 0.0, f32::INFINITY));
    assert!(!m.set_tension(0, f32::NAN));
    assert!(!m.set_skew(0, f32::NEG_INFINITY));
    assert_eq!(bend_at(f32::NAN, 0.5), 0.0);
    assert_invariants(&m, "after hostile inputs");
}

#[test]
fn segment_modes_stairs_pulse_sine_triangle_brush_eval_and_roundtrip() {
    use morf_kit::AxisScale;
    use morf_kit_curve::wrap_phase;

    let c = CurveConstraints::envelope();

    // Stairs(4): 4 evenly spaced levels 0.0, 1/3, 2/3, 1.0 across [0, 1].
    let stairs = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Stairs(4)),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        c,
    );
    assert!((stairs.eval(0.05) - 0.0).abs() < 1e-5);
    assert!((stairs.eval(0.30) - (1.0 / 3.0)).abs() < 1e-5);
    assert!((stairs.eval(0.60) - (2.0 / 3.0)).abs() < 1e-5);
    assert!((stairs.eval(0.90) - 1.0).abs() < 1e-5);

    // Pulse(3): low then high 3 times within [0, 1].
    let pulse = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Pulse(3)),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        c,
    );
    assert_eq!(pulse.eval(0.05), 0.0);
    assert_eq!(pulse.eval(0.25), 1.0);
    assert_eq!(pulse.eval(0.40), 0.0);
    assert_eq!(pulse.eval(0.55), 1.0);
    assert_eq!(pulse.eval(1.0), 1.0);

    // Sine(2): starts at 0.0, ends at 1.0, hits intermediate peak at u = 1/3 and trough at u = 2/3.
    let sine = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Sine(2)),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        c,
    );
    assert!((sine.eval(0.0) - 0.0).abs() < 1e-5);
    assert!((sine.eval(1.0 / 3.0) - 1.0).abs() < 1e-5);
    assert!((sine.eval(2.0 / 3.0) - 0.0).abs() < 1e-5);
    assert!((sine.eval(1.0) - 1.0).abs() < 1e-5);

    // Triangle(2): linear peaks at u = 1/3, trough at u = 2/3, end at 1.0.
    let tri = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Triangle(2)),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        c,
    );
    assert!((tri.eval(0.0) - 0.0).abs() < 1e-5);
    assert!((tri.eval(1.0 / 6.0) - 0.5).abs() < 1e-5);
    assert!((tri.eval(1.0 / 3.0) - 1.0).abs() < 1e-5);
    assert!((tri.eval(2.0 / 3.0) - 0.0).abs() < 1e-5);
    assert!((tri.eval(1.0) - 1.0).abs() < 1e-5);

    // Brush(HalfSine): peaks at midpoint u = 0.5 and stays deterministic across repeated evals.
    let brush = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Brush(BrushShape::HalfSine)),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        c,
    );
    assert!((brush.eval(0.0) - 0.0).abs() < 1e-5);
    assert!((brush.eval(0.5) - 1.0).abs() < 1e-5);
    assert_eq!(brush.eval(0.25), brush.eval(0.25));

    // Compact numeric codes and clipboard serialization round-trip every mode + phase offset.
    let multi = CurveModel::new(
        vec![
            Knot::new(0.0, 0.1, SegmentMode::Stairs(5)),
            Knot::new(0.2, 0.8, SegmentMode::Pulse(3)).with_tension(-0.2),
            Knot::new(0.4, 0.2, SegmentMode::Sine(4)),
            Knot::new(0.6, 0.9, SegmentMode::Triangle(6)),
            Knot::new(0.8, 0.0, SegmentMode::Brush(BrushShape::HalfSine)),
            Knot::new(1.0, 0.5, SegmentMode::Linear),
        ],
        c,
    )
    .with_phase_offset(0.25);
    let clip = multi.to_clipboard_text();
    let parsed = CurveModel::from_clipboard_text(&clip, c).expect("round-trip clipboard");
    assert_eq!(parsed.knots(), multi.knots());
    assert!((parsed.phase_offset() - 0.25).abs() < 1e-5);

    // Phase offset wraps cleanly into [0, 1) and shifts periodic evaluation.
    assert_eq!(wrap_phase(0.0), 0.0);
    assert_eq!(wrap_phase(1.0), 0.0);
    assert!((wrap_phase(-0.25) - 0.75).abs() < 1e-6);
    assert!((wrap_phase(2.3) - 0.3).abs() < 1e-5);
    assert_eq!(wrap_phase(f32::NAN), 0.0);

    let ramp = ramp(CurveConstraints::envelope()).with_phase_offset(1.25);
    assert!((ramp.phase_offset() - 0.25).abs() < 1e-6);
    assert!((ramp.eval(0.0) - 0.25).abs() < 1e-5);
    assert!((ramp.eval(0.5) - 0.75).abs() < 1e-5);
    assert!((ramp.eval(0.85) - 0.10).abs() < 1e-5);

    // The axis goes both ways and names its ticks.
    assert_eq!(AxisScale::UNIT.ticks().len(), 5);
    let log = AxisScale::AUDIO;
    for hz in [20.0_f64, 50.0, 440.0, 5000.0, 20_000.0] {
        assert!((log.value(log.place(hz)) - hz).abs() / hz < 1e-9);
    }
    let ticks = log.ticks();
    for label in ["20", "100", "1k", "10k", "20k"] {
        assert!(ticks.iter().any(|(_, text)| text == label));
    }
    assert!(log.grid(8).windows(2).all(|w| w[0] < w[1]));
}

/// A line of `n` points with uneven steps, from a small seeded generator.
fn drawn(seed: u32, mode: SegmentMode) -> CurveModel {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 8) as f32 / (1 << 24) as f32
    };
    let mut x = 0.0;
    let mut knots = Vec::new();
    for _ in 0..3 + seed % 6 {
        knots.push(Knot::new(x, next(), mode));
        x += 0.02 + 0.12 * next();
    }
    knots.push(Knot::new(1.0, next(), mode));
    CurveModel::new(knots, CurveConstraints::default())
}

#[test]
fn a_spline_flows_through_its_knots_and_never_overshoots() {
    for seed in 1..200 {
        let model = drawn(seed, SegmentMode::Spline);
        for pair in model.knots().windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (lo, hi) = (a.y.min(b.y) - 1e-5, a.y.max(b.y) + 1e-5);
            let mut last = a.y;
            for i in 0..=64 {
                let y = model.eval(a.x + (b.x - a.x) * i as f32 / 64.0);
                assert!((lo..=hi).contains(&y), "seed {seed}: {y} left {lo}..{hi}");
                assert!(
                    (y - last) * (b.y - a.y) >= -1e-5,
                    "seed {seed}: turned back"
                );
                last = y;
            }
        }
        // One slope at every inner knot, whichever side it is read from.
        for three in model.knots().windows(3) {
            let [a, k, b] = three else { continue };
            let e = 0.004 * (k.x - a.x).min(b.x - k.x);
            let before = (model.eval(k.x) - model.eval(k.x - e)) / e;
            let after = (model.eval(k.x + e) - model.eval(k.x)) / e;
            let steepest = ((k.y - a.y) / (k.x - a.x)).abs() + ((b.y - k.y) / (b.x - k.x)).abs();
            assert!(
                (before - after).abs() < 0.03 * steepest + 0.01,
                "seed {seed}: {before} {after}"
            );
        }
    }
}

/// Points on a slanted line stay a slanted line. Easing every segment makes stairs of it.
#[test]
fn a_spline_keeps_its_slope_through_knots_and_at_the_ends() {
    let line = |mode| {
        let knots = [0.0, 0.2, 0.5, 0.9, 1.0].map(|x| Knot::new(x, 0.1 + 0.8 * x, mode));
        CurveModel::new(knots.to_vec(), CurveConstraints::default())
    };
    let off = |m: &CurveModel| {
        (0..=100)
            .map(|i| i as f32 / 100.0)
            .map(|x| (m.eval(x) - (0.1 + 0.8 * x)).abs())
            .fold(0.0, f32::max)
    };
    assert!(off(&line(SegmentMode::Spline)) < 1e-5);
    assert!(off(&line(SegmentMode::SCurve)) > 0.02);
}

/// Regression for `L5-02`: projected micro-chord hit testing must have zero dead gaps on wide
/// (3072px+) and steep curve segments.
#[test]
fn wide_3072px_and_steep_curve_hit_test_has_zero_dead_gaps() {
    let model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Linear),
            Knot::new(0.5, 1.0, SegmentMode::Linear),
            Knot::new(0.55, 0.0, SegmentMode::Linear),
            Knot::new(1.0, 1.0, SegmentMode::Linear),
        ],
        CurveConstraints::default(),
    );
    let state = CurveState::<()>::new();
    let rect = morf::geometry::Rect::new(0.0, 0.0, 3072.0, 400.0);
    let y_range = model.constraints().y_range;
    for i in 1..300 {
        let x = i as f32 / 300.0;
        let y = model.eval(x);
        let pt = state.view.to_px(x, y, rect, y_range, state.ruler_height);
        let hit = state.hit_test(&model, rect, pt);
        assert!(
            !matches!(hit, morf_kit_curve::Hit::Ground),
            "dead gap on 3072px curve at x={x:.4}, y={y:.4}, pt=({:.1}, {:.1})",
            pt.x,
            pt.y
        );
    }
}

/// Regression for `L5-04`: cancelling a curve drag via Escape must restore the model and never
/// emit a spurious `save: true` in either `CurveSurface::points` or `CurveSurface::lane`.
#[test]
fn canceled_curve_drag_never_emits_spurious_save() {
    use morf::prelude::{Button, Input, Key, KeyPress, PointerInput, Size, Vec2, block};
    use morf_kit_curve::{CurveSurface, PointSpec};

    let rect = morf::geometry::Rect::new(0.0, 0.0, 320.0, 200.0);
    let initial_knots = vec![
        Knot::new(0.0, 0.2, SegmentMode::Linear),
        Knot::new(0.5, 0.5, SegmentMode::Linear),
        Knot::new(1.0, 0.8, SegmentMode::Linear),
    ];

    for use_lane in [false, true] {
        let mut model = CurveModel::new(initial_knots.clone(), CurveConstraints::default());
        let mut surface = CurveSurface::new(CurveState::<()>::new(), 0);
        let mut ui = morf::Ui::default();
        let size = Size::new(rect.w, rect.h);

        let step = |ui: &mut morf::Ui,
                    surface: &mut CurveSurface<()>,
                    model: &mut CurveModel<()>,
                    input: Input| {
            let at = input
                .pointer
                .pos
                .map(|p| (morf::geometry::Point::new(p.x, p.y), rect));
            ui.begin_frame(input, size, 1.0 / 60.0);
            let edited = if use_lane {
                surface.lane(ui, "cv", model, at)
            } else {
                surface.points(
                    ui,
                    "cv",
                    model,
                    at,
                    PointSpec {
                        mode: SegmentMode::Linear,
                        step: [0.02, 0.02],
                        next_mode: None,
                    },
                )
            };
            let esc_consumed = morf_kit::behavior::escape_consumed(ui);
            let _ = ui.end_frame(block(rect.w, rect.h).id("cv"));
            (edited, esc_consumed)
        };

        // Frame 1: seed rect.
        let (e0, _) = step(&mut ui, &mut surface, &mut model, Input::default());
        assert!(!e0.changed && !e0.save);

        // Locate middle knot (0.5, 0.5) in px.
        let knot_pt = surface.state.view.to_px(
            0.5,
            0.5,
            rect,
            model.constraints().y_range,
            surface.state.ruler_height,
        );
        let start = Vec2::new(knot_pt.x, knot_pt.y);
        let dragged = Vec2::new(knot_pt.x, knot_pt.y - 45.0);

        // Press and drag knot upward.
        let _ = step(
            &mut ui,
            &mut surface,
            &mut model,
            Input {
                pointer: PointerInput {
                    pos: Some(start),
                    down: Button::Primary.into(),
                    pressed: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        let (e_drag, _) = step(
            &mut ui,
            &mut surface,
            &mut model,
            Input {
                pointer: PointerInput {
                    pos: Some(dragged),
                    down: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        assert!(e_drag.changed && !e_drag.save);
        assert!((model.knots()[1].y - 0.5).abs() > 0.1);

        // Cancel via Escape while still holding pointer -> model restored, save MUST be false!
        let (e_cancel, esc_consumed) = step(
            &mut ui,
            &mut surface,
            &mut model,
            Input {
                pointer: PointerInput {
                    pos: Some(dragged),
                    down: Button::Primary.into(),
                    ..PointerInput::default()
                },
                keys: vec![KeyPress {
                    key: Key::Escape,
                    mods: Default::default(),
                }],
                ..Input::default()
            },
        );
        assert!(
            !e_cancel.save,
            "use_lane={use_lane}: Escape cancel must NOT emit save=true"
        );
        assert!(
            esc_consumed,
            "use_lane={use_lane}: Escape cancel on CurveSurface must consume Escape so enclosing modals stay open"
        );
        assert!(
            (model.knots()[1].y - 0.5).abs() < 1e-4,
            "use_lane={use_lane}: Escape cancel must restore knot y=0.5, got {}",
            model.knots()[1].y
        );

        // Subsequent release frame must also NOT emit save=true.
        let (e_rel, _) = step(
            &mut ui,
            &mut surface,
            &mut model,
            Input {
                pointer: PointerInput {
                    pos: Some(dragged),
                    released: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        assert!(
            !e_rel.save,
            "use_lane={use_lane}: release after canceled drag must NOT emit save=true"
        );
    }
}

/// Regression: free-edge curves (`pinned_endpoints = false`) render flat horizontal outer shelves
/// over `[0, knots[0].x]` and `[knots[last].x, 1]`; `hit_test` must detect both shelves as
/// `Hit::Segment` so shelf drag and double-click knot insertion work.
#[test]
fn free_edge_outer_shelves_hit_test_as_segments() {
    let constraints = CurveConstraints {
        pinned_endpoints: false,
        y_range: [-1.0, 1.0],
        ..Default::default()
    };
    let model = CurveModel::new(
        vec![
            Knot::new(0.25, 0.5, SegmentMode::Spline),
            Knot::new(0.75, -0.3, SegmentMode::Spline),
        ],
        constraints,
    );
    let state = CurveState::<()>::new();
    let rect = morf::geometry::Rect::new(0.0, 0.0, 800.0, 300.0);
    let y_range = model.constraints().y_range;

    let left_pt = state
        .view
        .to_px(0.08, 0.5, rect, y_range, state.ruler_height);
    match state.hit_test(&model, rect, left_pt) {
        morf_kit_curve::Hit::Segment { index, x, y, .. } => {
            assert_eq!(index, 0);
            assert!((x - 0.08).abs() < 1e-3, "expected x≈0.08, got {x}");
            assert!((y - 0.5).abs() < 1e-3, "expected y≈0.5, got {y}");
        }
        other => panic!("left outer shelf must hit Hit::Segment, got {other:?}"),
    }

    let right_pt = state
        .view
        .to_px(0.92, -0.3, rect, y_range, state.ruler_height);
    match state.hit_test(&model, rect, right_pt) {
        morf_kit_curve::Hit::Segment { index, x, y, .. } => {
            assert_eq!(index, 0);
            assert!((x - 0.92).abs() < 1e-3, "expected x≈0.92, got {x}");
            assert!((y + 0.3).abs() < 1e-3, "expected y≈-0.3, got {y}");
        }
        other => panic!("right outer shelf must hit Hit::Segment, got {other:?}"),
    }

    let miss_pt = state
        .view
        .to_px(0.08, -0.5, rect, y_range, state.ruler_height);
    assert!(
        matches!(
            state.hit_test(&model, rect, miss_pt),
            morf_kit_curve::Hit::Ground
        ),
        "far away from left outer shelf must still hit Ground"
    );
}

#[test]
fn curve_canvas_sampling_handles_modes_zoom_and_degenerate_views() {
    use morf_kit_curve::sample_curve;

    // Empty / degenerate view returns empty cleanly.
    let empty_view = PlotView {
        x: [f32::NAN, 1.0],
        y: [0.0, 1.0],
    };
    let linear = ramp(CurveConstraints::envelope());
    assert!(sample_curve(&linear, empty_view, 64).is_empty());

    let point_view = PlotView {
        x: [0.5, 0.5],
        y: [0.0, 1.0],
    };
    let single = sample_curve(&linear, point_view, 64);
    assert_eq!(single.len(), 1);
    assert!((single[0][0] - 0.5).abs() < 1e-6 && (single[0][1] - 0.5).abs() < 1e-4);

    // Hold mode preserves sharp discontinuity right before the next knot.
    let hold_model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.0, SegmentMode::Hold),
            Knot::new(0.5, 1.0, SegmentMode::Stairs(4)),
            Knot::new(1.0, 0.25, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let samples = sample_curve(&hold_model, PlotView::default(), 64);
    assert!(samples.len() >= 65);
    for pair in samples.windows(2) {
        assert!(
            pair[1][0] > pair[0][0],
            "samples must be strictly sorted in x"
        );
        assert!(pair[0][1].is_finite() && pair[1][1].is_finite());
    }
    assert!(
        samples
            .iter()
            .any(|p| (p[0] - 0.5).abs() < 1e-6 && (p[1] - 1.0).abs() < 1e-4),
        "exact knot at x=0.5 must be sampled"
    );
    assert!(
        samples
            .iter()
            .any(|p| p[0] > 0.499 && p[0] < 0.5 && p[1].abs() < 1e-4),
        "pre-step hold sample before x=0.5 must remain at y=0.0"
    );

    // Zoomed view samples strictly inside [0.25, 0.75].
    let zoomed = sample_curve(
        &hold_model,
        PlotView {
            x: [0.25, 0.75],
            y: [0.0, 1.0],
        },
        32,
    );
    assert!(!zoomed.is_empty());
    assert!(zoomed.first().expect("first")[0] >= 0.25 - 1e-6);
    assert!(zoomed.last().expect("last")[0] <= 0.75 + 1e-6);
}

#[test]
fn curve_canvas_renders_tonal_well_polyline_fill_handles_playhead_and_clipping() {
    use morf::prelude::{Input, col};
    use morf::theme::Look;
    use morf_kit::testing::{Bench, pixel};
    use morf_kit::{Tokens, Tone};
    use morf_kit_curve::{CurveCanvas, CurveFill, HandleVisibility, curve_canvas};

    let near = |a: [u8; 4], b: [u8; 4], tol: u8| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol);

    let model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::Linear),
            Knot::new(0.5, 0.8, SegmentMode::Linear),
            Knot::new(1.0, 0.2, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );

    for (name, t, size) in [
        ("studio_large", Tokens::studio(), (320.0, 180.0)),
        ("graphite_compact", Tokens::graphite(), (160.0, 90.0)),
        (
            "light_large",
            Tokens::from_look(Look::PaperLight),
            (260.0, 140.0),
        ),
    ] {
        let mut b = Bench::new((size.0 + 32.0, size.1 + 32.0));
        let mut build = |_: &mut morf::Ui| {
            col([curve_canvas(&t, &model)
                .size(size.0, size.1)
                .fill(CurveFill::Gradient)
                .handles(HandleVisibility::Always)
                .playhead(Some(0.75))
                .id("cv")
                .el()])
            .pad(12.0)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Input::default(), &mut build);
        let r = b.rect("cv");
        let px = b.render(2.0);
        let well = t.tone(Tone::Well).to_srgb_rgba8();
        let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();

        // Exterior remains outer Canvas (clean well clipping).
        let outside = pixel(&px, (r.x - 4.0) * 2.0, (r.y + r.h * 0.5) * 2.0);
        assert!(
            near(outside, canvas, 12),
            "{name}: outside {outside:?} should stay canvas {canvas:?}"
        );

        // Top-left empty region above the curve is the tonal Well.
        let top_left = pixel(&px, (r.x + 8.0) * 2.0, (r.y + 8.0) * 2.0);
        assert!(
            near(top_left, well, 20),
            "{name}: empty interior {top_left:?} should match well {well:?}"
        );

        // Middle knot (0.5, 0.8) renders a visible accent ring around its hollow center.
        let knot_r = t.space.xs.clamp(3.5, 6.0);
        let knot_x = r.x + r.w * 0.5;
        let knot_y = r.y + r.h * (1.0 - 0.8);
        let knot_ring = pixel(&px, (knot_x + knot_r) * 2.0, knot_y * 2.0);
        assert!(
            !near(knot_ring, well, 18),
            "{name}: knot ring at ({}, {knot_y}) should contrast with well: {knot_ring:?} vs {well:?}",
            knot_x + knot_r
        );

        // Playhead dot at x=0.75 on the curve renders crisp ink pixels.
        let ph_x = r.x + r.w * 0.75;
        let ph_y = r.y + r.h * (1.0 - model.eval(0.75));
        let ph_px = pixel(&px, ph_x * 2.0, ph_y * 2.0);
        assert!(
            !near(ph_px, well, 18),
            "{name}: playhead dot at ({ph_x}, {ph_y}) should contrast with well: {ph_px:?} vs {well:?}"
        );

        // Area below curve at x=0.5 with Gradient fill is tinted differently from CurveFill::None.
        let under_grad = pixel(
            &px,
            (r.x + r.w * 0.5 + 10.0) * 2.0,
            (r.y + r.h * 0.55) * 2.0,
        );
        let mut b_nofill = Bench::new((size.0 + 32.0, size.1 + 32.0));
        let mut build_nofill = |_: &mut morf::Ui| {
            col([CurveCanvas::new(&t, &model)
                .size(size.0, size.1)
                .no_grid()
                .no_baseline()
                .fill(CurveFill::None)
                .handles(HandleVisibility::Hidden)
                .id("cv")
                .el()])
            .pad(12.0)
            .fill(t.tone(Tone::Canvas))
        };
        b_nofill.frame(Input::default(), &mut build_nofill);
        let px_nf = b_nofill.render(2.0);
        let under_nf = pixel(
            &px_nf,
            (r.x + r.w * 0.5 + 10.0) * 2.0,
            (r.y + r.h * 0.55) * 2.0,
        );
        assert!(
            near(under_nf, well, 12),
            "{name}: CurveFill::None interior should stay well: {under_nf:?} vs {well:?}"
        );
        assert_ne!(
            under_grad, under_nf,
            "{name}: CurveFill::Gradient must tint area under curve"
        );
    }
}

#[test]
fn curve_canvas_interactive_drag_escape_and_double_click() {
    use morf::prelude::{Input, Key, Vec2, col};
    use morf_kit::Tokens;
    use morf_kit::testing::Bench;
    use morf_kit_curve::{CurveCanvas, CurveSurface, PointSpec};

    let t = Tokens::studio();
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::Linear),
            Knot::new(0.5, 0.5, SegmentMode::Linear),
            Knot::new(1.0, 0.8, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let mut st = CurveState::new();
    st.ruler_height = 0.0;
    st.grid = GridSpec::visual_only(8, 4);
    let mut surface = CurveSurface::new(st, 0);
    let spec = PointSpec {
        mode: SegmentMode::Linear,
        step: [0.05, 0.05],
        next_mode: None,
    };

    let mut b = Bench::new((320.0, 220.0));
    let last_edited = std::cell::Cell::new(morf_kit_curve::Edited::default());
    let mut build = |ui: &mut morf::Ui| {
        let (cv, edited) =
            CurveCanvas::interactive(ui, &t, "curve", &mut surface, &mut model, spec);
        last_edited.set(edited);
        col([cv.size(280.0, 180.0).el()]).pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("curve");

    // Drag middle knot (0.5, 0.5) upward to y ≈ 0.85.
    let knot_pos = Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let target_pos = Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.15);
    b.hover(knot_pos, &mut build);
    b.press(knot_pos, &mut build);
    b.move_held(target_pos, false, &mut build);
    let preview_edit = last_edited.get();
    assert!(
        preview_edit.changed && !preview_edit.save,
        "preview during drag"
    );
    b.release(target_pos, &mut build);
    let commit_edit = last_edited.get();
    assert!(commit_edit.changed && commit_edit.save, "commit on release");
    drop(build);

    let committed_y = model.knots()[1].y;
    assert!(
        (committed_y - 0.85).abs() < 0.03,
        "dragged knot should land near 0.85, got {committed_y}"
    );

    // Second drag cancelled with Escape must restore exact pre-drag Y without save.
    let mut build2 = |ui: &mut morf::Ui| {
        let (cv, edited) =
            CurveCanvas::interactive(ui, &t, "curve", &mut surface, &mut model, spec);
        last_edited.set(edited);
        col([cv.size(280.0, 180.0).el()]).pad(12.0)
    };
    b.hover(target_pos, &mut build2);
    b.press(target_pos, &mut build2);
    b.move_held(
        Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.9),
        false,
        &mut build2,
    );
    b.key(Key::Escape, &mut build2);
    assert!(
        !last_edited.get().save,
        "Escape cancel must not request save"
    );
    b.release(Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.9), &mut build2);
    drop(build2);

    assert!(
        (model.knots()[1].y - committed_y).abs() < 1e-5,
        "Escape must restore exact pre-drag knot Y ({committed_y}), got {}",
        model.knots()[1].y
    );

    // Double-click along segment between (0.0, 0.2) and (0.5, committed_y) inserts a new knot.
    let seg_x = 0.25_f32;
    let seg_y = model.eval(seg_x);
    let seg_pos = Vec2::new(r.x + r.w * seg_x, r.y + r.h * (1.0 - seg_y));
    let mut build3 = |ui: &mut morf::Ui| {
        let (cv, edited) =
            CurveCanvas::interactive(ui, &t, "curve", &mut surface, &mut model, spec);
        last_edited.set(edited);
        col([cv.size(280.0, 180.0).el()]).pad(12.0)
    };
    b.click(seg_pos, &mut build3);
    b.press(seg_pos, &mut build3);
    let ins_press = last_edited.get();
    b.release(seg_pos, &mut build3);
    let ins_release = last_edited.get();
    drop(build3);
    assert_eq!(model.len(), 4, "double-click on segment must insert a knot");
    assert!(
        ins_press.changed,
        "double-click press must report model change: {ins_press:?}"
    );
    assert!(
        ins_press.save || ins_release.save,
        "double-click insert must flush save on release: press={ins_press:?}, release={ins_release:?}"
    );
}

#[test]
fn curve_canvas_degenerate_bounds_and_bipolar_smoke() {
    use morf::prelude::{Input, Vec2, col};
    use morf_kit::Tokens;
    use morf_kit::testing::Bench;
    use morf_kit_curve::{CurveCanvas, CurveSurface, PointSpec};

    let t = Tokens::obsidian();
    let mut model = ramp(CurveConstraints::bipolar());
    let mut surface = CurveSurface::new(CurveState::new(), 0);
    let spec = PointSpec {
        mode: SegmentMode::Smooth,
        step: [0.05, 0.05],
        next_mode: None,
    };

    for (w, h) in [(0.0, 0.0), (4.0, 0.0), (f32::NAN, -10.0), (200.0, 120.0)] {
        let mut b = Bench::new((240.0, 160.0));
        let mut build = |ui: &mut morf::Ui| {
            let (cv, _) = CurveCanvas::interactive(ui, &t, "deg", &mut surface, &mut model, spec);
            col([cv.size(w, h).el()])
        };
        b.frame(Input::default(), &mut build);
        b.press(Vec2::new(10.0, 10.0), &mut build);
        b.release(Vec2::new(10.0, 10.0), &mut build);
        let _ = b.render(1.0);
    }
    assert_invariants(&model, "after degenerate bounds smoke");
}

#[test]
fn curve_canvas_interactive_lane_renders_ruler_and_marquee() {
    use morf::prelude::{Input, Vec2, col};
    use morf_kit::Tokens;
    use morf_kit::testing::Bench;
    use morf_kit_curve::{CurveCanvas, CurveFill, CurveSurface, HandleVisibility};

    let t = Tokens::studio();
    let mut model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::Linear),
            Knot::new(0.5, 0.5, SegmentMode::Linear),
            Knot::new(1.0, 0.8, SegmentMode::Linear),
        ],
        CurveConstraints::envelope(),
    );
    let mut st = CurveState::new();
    st.ruler_height = 18.0;
    let mut surface = CurveSurface::new(st, 0);

    let mut b = Bench::new((320.0, 220.0));
    let mut build = |ui: &mut morf::Ui| {
        let (cv, _) = CurveCanvas::interactive_lane(ui, &t, "lane", &mut surface, &mut model);
        col([cv
            .size(280.0, 180.0)
            .fill(CurveFill::Solid)
            .handles(HandleVisibility::Hover)
            .focused()
            .el()])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("lane");

    // Drag a marquee box on empty ground around the middle knot (0.5, 0.5).
    let start = Vec2::new(r.x + r.w * 0.35, r.y + r.h * 0.30);
    let end = Vec2::new(r.x + r.w * 0.65, r.y + r.h * 0.75);
    b.hover(start, &mut build);
    b.press(start, &mut build);
    b.move_held(end, false, &mut build);
    let _ = b.render(1.0);
    b.release(end, &mut build);
    drop(build);

    assert!(
        surface.state.selected.contains(&1),
        "marquee drag must select middle knot 1, got {:?}",
        surface.state.selected
    );
}
