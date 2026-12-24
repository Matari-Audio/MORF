//! Recorded gesture-trace and property-based oracle tests for `morf-kit-curve`.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::{Id, Mods, block};
use morf_kit::testing::Bench;
use morf_kit::{Tokens, Tone};
use morf_kit_curve::{
    BrushShape, CurveAction, CurveConstraints, CurveModel, CurveParseError, CurveShape, CurveState,
    CurveTool, GestureInput, GridSpec, Knot, PlotView, RulerTick, SegmentMode, Tools, bend_at,
    bend_to_tension, curve_editor, curve_toolbar, douglas_peucker, shape, tension_to_bend, unshape,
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
    let mut model = CurveModel::preset(CurveShape::RampUp, CurveConstraints::envelope());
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

    // 4. Brush paint -> Escape.
    state.tool = CurveTool::Brush;
    state.brush = BrushShape::Triangle;
    let b1 = px(&state, &model, 0.2, 0.9);
    let b2 = px(&state, &model, 0.6, 0.8);
    state.process_input(&mut model, RECT, &press_at(b1, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(b2, Mods::default()));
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
        "brush paint cancel must restore exact model"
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
fn segment_bend_pointer_follow_skew_and_straighten() {
    let mut state = CurveState::new();
    let mut model = CurveModel::preset(CurveShape::RampUp, CurveConstraints::envelope());

    // Tension drag + skew (Ctrl held).
    let mid = px(&state, &model, 0.5, 0.5);
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    state.process_input(&mut model, RECT, &press_at(mid, ctrl));
    state.process_input(
        &mut model,
        RECT,
        &move_held(Point::new(mid.x + 60.0, mid.y + 50.0), ctrl),
    );
    let act = state.process_input(
        &mut model,
        RECT,
        &release_at(Point::new(mid.x + 60.0, mid.y + 50.0), ctrl),
    );
    assert!(matches!(act, CurveAction::Commit(_)));
    assert!(model.knots()[0].tension.abs() > 0.05);
    assert!(model.knots()[0].skew.abs() > 0.05);

    // Double-click segment to straighten.
    let seg_now = px(&state, &model, 0.5, model.eval(0.5));
    let act = state.process_input(&mut model, RECT, &dbl_click(seg_now, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Straighten segment"));
    assert_eq!(model.knots()[0].tension, 0.0);
    assert_eq!(model.knots()[0].skew, 0.0);
    state.process_input(&mut model, RECT, &release_at(seg_now, Mods::default()));

    // Pointer-following bend puts the curve directly through the dragged point.
    state.pointer_follow_bend = true;
    let mid = px(&state, &model, 0.5, 0.5);
    let target = px(&state, &model, 0.5, 0.25);
    state.process_input(&mut model, RECT, &press_at(mid, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(target, Mods::default()));
    state.process_input(&mut model, RECT, &release_at(target, Mods::default()));
    assert!(
        (model.eval(0.5) - 0.25).abs() < 0.03,
        "pointer-follow eval(0.5)={}",
        model.eval(0.5)
    );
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
    state.pen_tolerance = 0.02;
    let mut model = CurveModel::preset(CurveShape::Flat, CurveConstraints::envelope());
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
fn brush_and_step_paint_preserve_outside_regions() {
    let mut state = CurveState::new();
    state.grid = GridSpec {
        x_divs: 8,
        y_divs: 4,
        snap_x: true,
        snap_y: true,
    };
    let mut model = CurveModel::preset(CurveShape::Flat, CurveConstraints::envelope());

    // Paint step cell 2 (0.25..0.375) at 0.9.
    state.tool = CurveTool::Step;
    let p = px(&state, &model, 0.30, 0.90);
    state.process_input(&mut model, RECT, &press_at(p, Mods::default()));
    let act = state.process_input(&mut model, RECT, &release_at(p, Mods::default()));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Paint step"));
    assert!(
        (model.eval(0.10) - 0.5).abs() < 0.02,
        "untouched cell before must remain flat at 0.5"
    );
    assert!(
        (model.eval(0.30) - 1.0).abs() < 0.02,
        "snapped Y 0.90 with 4 divs -> 1.0"
    );
    assert!(
        (model.eval(0.75) - 0.5).abs() < 0.02,
        "untouched cell after must remain flat at 0.5"
    );

    // Paint brush cell with Alt bypassing Y snap.
    state.tool = CurveTool::Brush;
    state.brush = BrushShape::Triangle;
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let pb = px(&state, &model, 0.65, 0.83);
    state.process_input(&mut model, RECT, &press_at(pb, alt));
    assert!(
        state.snap_guides.y.is_none(),
        "Alt must suppress Y snap guide"
    );
    let act = state.process_input(&mut model, RECT, &release_at(pb, alt));
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Paint brush"));
    assert!(
        (model.eval(0.6875) - 0.83).abs() < 0.05,
        "triangle peak follows unsnapped Y"
    );
    assert_invariants(&model, "brush paint");
}

#[test]
fn snap_to_grid_and_active_only_guides() {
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

    assert!(!state.snap_guides.is_active());
    let start = px(&state, &model, 0.5, 0.5);
    let near = px(&state, &model, 0.29, 0.71);
    state.process_input(&mut model, RECT, &press_at(start, Mods::default()));
    state.process_input(&mut model, RECT, &move_held(near, Mods::default()));
    assert_eq!(state.snap_guides.x, Some(0.25));
    assert_eq!(state.snap_guides.y, Some(0.75));
    state.process_input(&mut model, RECT, &release_at(near, Mods::default()));
    assert!(!state.snap_guides.is_active(), "guides clear after release");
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
    let mut state = CurveState::new();
    let text = state.copy(&model);
    let mut dst = CurveModel::preset(CurveShape::Flat, CurveConstraints::bipolar());
    let act = state.paste(&mut dst, &text).expect("valid clipboard text");
    assert!(matches!(act, CurveAction::Commit(ref e) if e.label == "Paste curve"));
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
fn deterministic_transforms_and_presets() {
    let c = CurveConstraints::envelope();
    let mut m = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::Smooth).with_tension(0.5),
            Knot::new(0.25, 0.6, SegmentMode::Linear),
            Knot::new(1.0, 0.4, SegmentMode::Linear),
        ],
        c,
    );
    m.normalize();
    assert!((m.knots()[0].y - 0.0).abs() < 1e-5);
    assert!((m.knots()[1].y - 1.0).abs() < 1e-5);

    let before_inv = m.clone();
    m.invert();
    assert!((m.knots()[0].y - 1.0).abs() < 1e-5);
    assert!((m.knots()[1].y - 0.0).abs() < 1e-5);
    m.invert();
    assert_eq!(m.len(), before_inv.len());
    for (a, b) in m.knots().iter().zip(before_inv.knots().iter()) {
        assert!((a.x - b.x).abs() < 1e-5);
        assert!((a.y - b.y).abs() < 1e-5);
        assert!((a.tension - b.tension).abs() < 1e-5);
        assert_eq!(a.mode, b.mode);
    }

    m.reverse();
    assert!((m.knots()[1].x - 0.75).abs() < 1e-5);
    m.smooth(0.5);
    assert_invariants(&m, "smooth");

    for shape_kind in CurveShape::ALL {
        let p = CurveModel::preset(shape_kind, CurveConstraints::loop_bipolar());
        assert_invariants(&p, shape_kind.label());
    }
}

#[test]
fn randomized_fuzz_gestures_preserve_all_invariants() {
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }
        fn next_f(&mut self) -> f32 {
            ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32)
        }
    }
    let mut rng = Rng(0x5eed_cafe_1234_5678);

    for constraints in [
        CurveConstraints::envelope(),
        CurveConstraints::loop_bipolar(),
        CurveConstraints::bipolar(),
    ] {
        let mut model = CurveModel::preset(CurveShape::Triangle, constraints);
        let mut state = CurveState::new();
        let tools = [
            CurveTool::Points,
            CurveTool::Pen,
            CurveTool::Brush,
            CurveTool::Step,
        ];

        for step in 0..250 {
            let op = rng.next_u64() % 12;
            let p = Point::new(rng.next_f() * RECT.w, rng.next_f() * RECT.h);
            let mods = Mods {
                shift: (rng.next_u64() & 1) != 0,
                ctrl: (rng.next_u64() & 2) != 0,
                alt: (rng.next_u64() & 4) != 0,
                meta: false,
            };
            match op {
                0 => state.tool = tools[(rng.next_u64() as usize) % tools.len()],
                1 => {
                    state.process_input(&mut model, RECT, &press_at(p, mods));
                }
                2..=4 => {
                    state.process_input(&mut model, RECT, &move_held(p, mods));
                }
                5 => {
                    state.process_input(&mut model, RECT, &release_at(p, mods));
                }
                6 => {
                    state.process_input(&mut model, RECT, &dbl_click(p, mods));
                }
                7 => {
                    let wheel = Vec2::new((rng.next_f() - 0.5) * 40.0, (rng.next_f() - 0.5) * 40.0);
                    state.process_input(
                        &mut model,
                        RECT,
                        &GestureInput {
                            pos: Some(p),
                            hovered: true,
                            wheel,
                            mods,
                            ..idle()
                        },
                    );
                }
                8 => {
                    state.process_input(
                        &mut model,
                        RECT,
                        &GestureInput {
                            escape: true,
                            ..idle()
                        },
                    );
                }
                9 => {
                    state.process_input(
                        &mut model,
                        RECT,
                        &GestureInput {
                            delete: true,
                            ..idle()
                        },
                    );
                }
                10 => {
                    model.invert();
                }
                _ => {
                    model.reverse();
                }
            }
            assert_invariants(&model, &format!("fuzz step {step}"));
        }
    }
}

#[test]
fn bench_renders_two_sizes_and_two_families() {
    for (size, tokens) in [
        ((320.0, 180.0), Tokens::studio()),
        ((560.0, 260.0), Tokens::graphite()),
    ] {
        let mut bench = Bench::new(size);
        let mut state = CurveState::new();
        let mut model = CurveModel::preset(CurveShape::Sine, CurveConstraints::loop_bipolar());
        let mut last_action = CurveAction::None;

        bench.frame(Default::default(), &mut |ui| {
            let (bar, act) = curve_toolbar(
                ui,
                &tokens,
                Id::of("tb"),
                &mut state,
                &mut model,
                Tools::all(),
            );
            let underlay = block(0.0, 0.0).fill(tokens.tone(Tone::Well));
            let (ed, eact) = curve_editor(ui, &tokens, Id::of("ce"), &mut state, &mut model)
                .tools(Tools::all())
                .behind(underlay)
                .ruler_ticks(vec![
                    RulerTick::new(0.0, "0"),
                    RulerTick::new(0.5, "1/2"),
                    RulerTick::new(1.0, "1"),
                ])
                .build();
            if !matches!(act, CurveAction::None) {
                last_action = act;
            } else if !matches!(eact, CurveAction::None) {
                last_action = eact;
            }
            morf::prelude::col([bar, ed]).full()
        });

        let px_map = bench.render(1.0);
        assert!(px_map.width() > 0 && px_map.height() > 0);
        assert!(bench.ui.rect("ce").is_some());
        assert!(matches!(last_action, CurveAction::None));
    }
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
    assert!(!state.is_panning());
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

    let mut m = CurveModel::preset(CurveShape::RampUp, c);
    assert!(m.insert(f32::NAN, Some(0.5), SegmentMode::Linear).is_none());
    assert!(!m.move_knot(0, 0.0, f32::INFINITY));
    assert!(!m.set_tension(0, f32::NAN));
    assert!(!m.set_skew(0, f32::NEG_INFINITY));
    assert!(!m.bend_through(0, f32::NAN, 0.5));
    assert_eq!(bend_at(f32::NAN, 0.5), 0.0);
    assert_invariants(&m, "after hostile inputs");
}

#[test]
fn fit_pen_stroke_preserves_right_side_endpoint_under_max_knots() {
    let c = CurveConstraints {
        max_knots: 5,
        ..CurveConstraints::envelope()
    };
    let model = CurveModel::new(
        vec![
            Knot::new(0.0, 0.2, SegmentMode::Linear),
            Knot::new(0.9, 0.8, SegmentMode::Linear),
            Knot::new(1.0, 0.75, SegmentMode::Linear),
        ],
        c,
    );
    let raw: Vec<[f32; 2]> = (0..20)
        .map(|i| {
            let x = 0.1 + 0.5 * (i as f32 / 19.0);
            [x, if i % 2 == 0 { 0.1 } else { 0.9 }]
        })
        .chain([[f32::NAN, 0.5]])
        .collect();
    let fitted = morf_kit_curve::fit_pen_stroke(&model, &raw, 0.01);
    assert_eq!(fitted.len(), 5);
    assert!((fitted.knots()[0].x - 0.0).abs() < 1e-5);
    assert!((fitted.knots()[0].y - 0.2).abs() < 1e-5);
    assert!((fitted.knots()[3].x - 0.9).abs() < 1e-5);
    assert!((fitted.knots()[4].x - 1.0).abs() < 1e-5);
    assert!((fitted.knots()[4].y - 0.75).abs() < 1e-5);
    assert_invariants(&fitted, "fit_pen_stroke max_knots");
}

#[test]
fn brush_sine_stays_inside_unipolar_range_and_step_wheel_is_noop() {
    let knots = BrushShape::Sine.cell_knots([0.0, 1.0], 0.0, 1.0, 1);
    assert!(knots.iter().all(|k| (0.0..=1.0).contains(&k.y)));

    let mut state = CurveState::new();
    let mut model = CurveModel::preset(CurveShape::Pulse, CurveConstraints::envelope());
    let seg_pt = px(&state, &model, 0.25, 1.0);
    let act = state.process_input(
        &mut model,
        RECT,
        &GestureInput {
            pos: Some(seg_pt),
            hovered: true,
            wheel: Vec2::new(0.0, 20.0),
            ..idle()
        },
    );
    assert!(matches!(act, CurveAction::None));
    assert_eq!(model.knots()[0].tension, 0.0);
}

#[test]
fn segment_modes_stairs_pulse_sine_triangle_brush_eval_and_roundtrip() {
    use morf_kit_curve::{AxisScale, wrap_phase};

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
    for k in multi.knots() {
        assert_eq!(SegmentMode::from_code(k.mode.to_code()), k.mode);
    }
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

    let mut ramp = CurveModel::preset(CurveShape::RampUp, CurveConstraints::envelope());
    assert!(ramp.set_phase_offset(1.25));
    assert!((ramp.phase_offset() - 0.25).abs() < 1e-6);
    assert!((ramp.eval(0.0) - 0.25).abs() < 1e-5);
    assert!((ramp.eval(0.5) - 0.75).abs() < 1e-5);
    assert!((ramp.eval(0.85) - 0.10).abs() < 1e-5);
    assert!(!ramp.set_phase_offset(f32::INFINITY));

    // AxisScale::Linear vs AxisScale::LogFrequency bidirectional mapping & ticks.
    assert_eq!(AxisScale::Linear.x_to_hz(0.5), None);
    assert_eq!(AxisScale::Linear.hz_to_x(1000.0), None);
    assert_eq!(AxisScale::Linear.ruler_ticks().len(), 5);

    let log = AxisScale::log_frequency(20.0, 20_000.0);
    assert!((log.x_to_hz(0.0).unwrap() - 20.0).abs() < 1e-3);
    assert!((log.x_to_hz(1.0).unwrap() - 20_000.0).abs() < 1e-1);
    for hz in [20.0_f32, 50.0, 100.0, 440.0, 1000.0, 5000.0, 20_000.0] {
        let x = log.hz_to_x(hz).expect("hz_to_x");
        let back = log.x_to_hz(x).expect("x_to_hz");
        assert!(
            (back - hz).abs() / hz < 1e-4,
            "roundtrip mismatch for {hz} Hz -> x={x} -> {back} Hz"
        );
    }
    let ticks = log.ruler_ticks();
    assert!(ticks.iter().any(|tk| tk.label == "20"));
    assert!(ticks.iter().any(|tk| tk.label == "100"));
    assert!(ticks.iter().any(|tk| tk.label == "1k"));
    assert!(ticks.iter().any(|tk| tk.label == "10k"));
    assert!(ticks.iter().any(|tk| tk.label == "20k"));
    let grid = log.grid_positions(8);
    assert!(grid.windows(2).all(|w| w[0] < w[1]));

    // CurveEditor renders cleanly with LogFrequency axis scale.
    let t = Tokens::default();
    let mut bench = Bench::new((480.0, 220.0));
    let mut state = CurveState::new();
    let mut model = multi;
    bench.frame(morf::Input::default(), &mut |ui| {
        curve_editor(ui, &t, "log-curve", &mut state, &mut model)
            .axis_scale(log)
            .build()
            .0
    });
    assert!(bench.ui.rect("log-curve").is_some());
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

#[test]
fn a_bent_spline_goes_through_the_pointer() {
    for seed in 1..60 {
        let mut model = drawn(seed, SegmentMode::Spline);
        let (a, b) = (model.knots()[1], model.knots()[2]);
        if (b.y - a.y).abs() < 0.05 {
            continue;
        }
        let (x, y) = (a.x + 0.4 * (b.x - a.x), a.y + 0.6 * (b.y - a.y));
        assert!(model.bend_through(1, x, y));
        assert!((model.eval(x) - y).abs() < 1e-3, "seed {seed}");
        assert_eq!(
            SegmentMode::Spline.to_string().parse(),
            Ok(SegmentMode::Spline)
        );
        assert_eq!(
            SegmentMode::from_code(SegmentMode::Spline.to_code()),
            SegmentMode::Spline
        );
    }
}
