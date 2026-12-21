//! Oracle tests for `morf-kit-timeline`:
//! - cursor-anchored zoom invariance across 6+ orders of magnitude
//! - ruler label non-overlap across 50 zoom scales in Seconds, Samples, and BeatsBars
//! - selection drag, trim inversion, marker drag + snap, Escape rollback
//! - orientation round-trips (`Horizontal`, `VerticalTopDown`, `VerticalBottomUp`)
//! - MORF 2 headless Bench render & interaction smoke test

use morf::geometry::Point;
use morf::prelude::{Len, block};
use morf::{Input, Mods, Rect};
use morf_kit::testing::Bench;
use morf_kit::{Tokens, Tone};
use morf_kit_timeline::{
    EditPhase, HitResult, HitZone, Orientation, RulerConfig, RulerTicks, SnapConfig, SnapTarget,
    TickKind, TimeSelection, TimeUnit, TimelineEdit, TimelineState, TimelineViewport,
    compute_ruler, resolve_snap, timeline_view,
};

const SAMPLE_RATE: f64 = 48_000.0;
const MIN_16_SAMPLES_SEC: f64 = 16.0 / SAMPLE_RATE;
const TWO_HOURS_SEC: f64 = 7_200.0;

#[test]
fn cursor_anchored_zoom_invariance_across_six_orders_of_magnitude() {
    let orientations = [
        Orientation::Horizontal,
        Orientation::VerticalTopDown,
        Orientation::VerticalBottomUp,
    ];
    let rect = Rect::new(24.0, 32.0, 960.0, 640.0);
    let anchors = [0.1, 0.25, 0.5, 0.73, 0.9];
    let factors = [0.25, 0.5, 1.5, 2.0, 4.0, 10.0];

    // Spans spanning > 7.3 orders of magnitude: 16 samples (~333 us) up to 2 hours (7200 s).
    let mut tested = 0usize;
    for &orientation in &orientations {
        for i in 0..24 {
            let frac = i as f64 / 23.0;
            let log_span =
                MIN_16_SAMPLES_SEC.ln() + frac * (TWO_HOURS_SEC.ln() - MIN_16_SAMPLES_SEC.ln());
            let span = log_span.exp();
            let mut vp =
                TimelineViewport::new(TWO_HOURS_SEC, SAMPLE_RATE).with_orientation(orientation);
            // Place well inside [0, TWO_HOURS_SEC] so clamping doesn't interfere with invariance.
            vp.time.span = span;
            vp.time.start = ((TWO_HOURS_SEC - span) * 0.42).max(0.0);
            vp.time.clamp();

            for &af in &anchors {
                let anchor_px =
                    vp.orientation.time_origin(rect) + af * vp.orientation.time_span(rect);
                for &factor in &factors {
                    let target_span =
                        (vp.time.span / factor).clamp(vp.time.min_span, vp.time.total);
                    let anchor_t_before = vp.px_to_time(anchor_px, rect);
                    let norm = vp.px_to_norm(anchor_px, rect);
                    let expected_start = anchor_t_before - norm * target_span;
                    if expected_start < 0.0 || expected_start + target_span > vp.time.total {
                        continue;
                    }

                    let mut zoomed = vp;
                    let _ = zoomed.zoom_at(anchor_px, rect, factor);
                    let anchor_t_after = zoomed.px_to_time(anchor_px, rect);
                    let err = (anchor_t_after - anchor_t_before).abs();
                    assert!(
                        err < 1e-9,
                        "zoom anchor drifted: orientation={orientation:?} span={span:.9} factor={factor} af={af} err={err:.3e}"
                    );
                    tested += 1;
                }
            }
        }
    }
    assert!(tested > 500, "expected thorough coverage, tested {tested}");
}

#[test]
fn ruler_labels_never_overlap_across_50_zoom_scales() {
    let units = [TimeUnit::Seconds, TimeUnit::Samples, TimeUnit::BeatsBars];
    let widths = [360.0_f64, 960.0_f64];
    let cfg = RulerConfig::default();

    for &unit in &units {
        for &extent_px in &widths {
            for step in 0..50 {
                let frac = step as f64 / 49.0;
                let log_span =
                    MIN_16_SAMPLES_SEC.ln() + frac * (TWO_HOURS_SEC.ln() - MIN_16_SAMPLES_SEC.ln());
                let span = log_span.exp();
                let mut vp = TimelineViewport::new(TWO_HOURS_SEC, SAMPLE_RATE)
                    .with_unit(unit)
                    .with_tempo(128.0, 4);
                vp.time.span = span;
                // Test near the far end so label lengths hit worst-case digit counts.
                vp.time.start = (TWO_HOURS_SEC - span) * 0.85;
                vp.time.clamp();

                let ruler = compute_ruler(&vp, extent_px, &cfg);
                assert!(
                    ruler.major_step_sec.is_finite() && ruler.major_step_sec > 0.0,
                    "invalid major step for {unit:?} span={span}"
                );
                assert!(
                    ruler.minor_step_sec.is_finite() && ruler.minor_step_sec > 0.0,
                    "invalid minor step for {unit:?} span={span}"
                );

                let majors: Vec<_> = ruler.majors().collect();
                assert!(
                    !majors.is_empty(),
                    "expected >= 1 major tick for {unit:?} width={extent_px} span={span}"
                );

                let mut prev: Option<(f64, &str)> = None;
                for tk in majors {
                    let lbl = tk.label.as_deref().expect("major tick must carry label");
                    let px = tk.norm * extent_px;
                    if let Some((prev_px, prev_lbl)) = prev {
                        let gap_px = px - prev_px;
                        let min_required =
                            RulerTicks::estimate_label_px(prev_lbl, &cfg) + cfg.label_pad_px;
                        assert!(
                            gap_px + 1e-3 >= min_required,
                            "overlapping labels in {unit:?} width={extent_px} span={span:.6}: \
                             '{prev_lbl}'@{prev_px:.2} vs '{lbl}'@{px:.2} gap={gap_px:.2} < {min_required:.2}"
                        );
                    }
                    prev = Some((px, lbl));
                }

                // Ensure minor ticks never collide with major ticks.
                let major_times: Vec<f64> = ruler.majors().map(|tk| tk.time).collect();
                for tk in ruler.ticks.iter().filter(|tk| tk.kind == TickKind::Minor) {
                    for &mt in &major_times {
                        assert!(
                            (tk.time - mt).abs() > ruler.major_step_sec * 1e-5,
                            "minor tick collided with major in {unit:?} span={span}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn orientation_round_trip_exact() {
    let rect = Rect::new(40.0, 20.0, 800.0, 500.0);
    let orientations = [
        Orientation::Horizontal,
        Orientation::VerticalTopDown,
        Orientation::VerticalBottomUp,
    ];
    let probe_norms = [0.0, 0.001, 0.125, 0.5, 0.875, 0.999, 1.0];

    for &orientation in &orientations {
        for &span in &[MIN_16_SAMPLES_SEC, 0.25, 12.5, TWO_HOURS_SEC] {
            let mut vp =
                TimelineViewport::new(TWO_HOURS_SEC, SAMPLE_RATE).with_orientation(orientation);
            vp.time.span = span;
            vp.time.start = (TWO_HOURS_SEC - span) * 0.5;
            vp.time.clamp();

            for &n in &probe_norms {
                let t = vp.time.time_of_norm(n);
                let px = vp.time_to_px(t, rect);
                let back = vp.px_to_time(px, rect);
                let err = (back - t).abs();
                assert!(
                    err < 1e-9,
                    "round-trip drift for {orientation:?} span={span}: t={t} back={back} err={err:.3e}"
                );

                let cross = 0.37;
                let pt = vp.time_to_point(t, cross, rect);
                let (t_back, c_back) = vp.point_to_data(pt, rect);
                // `Point` uses `f32` coordinates so check tolerance proportional to f32 precision.
                let t_tol = (vp.time.span * 1e-5).max(1e-7);
                assert!(
                    (t_back - t).abs() <= t_tol,
                    "point round-trip drift for {orientation:?}: err={:.3e} tol={t_tol:.3e}",
                    (t_back - t).abs()
                );
                assert!((c_back - cross).abs() < 1e-4);
            }
        }
    }
}

#[test]
fn selection_drag_edge_trim_inversion_and_escape_rollback() {
    let rect = Rect::new(0.0, 0.0, 1000.0, 200.0);
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut st = TimelineState::new(vp);
    st.snap.enabled = false;

    // 1. Range drag selection: 2.0s -> 6.0s.
    let begin = st
        .begin_pointer(
            Point::new(200.0, 50.0),
            rect,
            Mods::default(),
            HitZone::Body,
        )
        .expect("begin selection");
    assert_eq!(begin.phase, EditPhase::Begin);
    let _ = st.update_pointer(Point::new(600.0, 50.0), rect, true);
    let commit = st.end_pointer().expect("commit selection");
    assert_eq!(commit.phase, EditPhase::Commit);
    assert_eq!(st.selection, Some(TimeSelection::new(2.0, 6.0)));

    // 2. Left edge dragged PAST right edge (2.0s -> 8.0s): inverts to [6.0, 8.0].
    assert_eq!(
        st.hit_test(Point::new(200.0, 50.0), rect),
        HitResult::SelectionStart
    );
    let _ = st.begin_pointer(
        Point::new(200.0, 50.0),
        rect,
        Mods::default(),
        HitZone::Body,
    );
    let _ = st.update_pointer(Point::new(800.0, 50.0), rect, true);
    let _ = st.end_pointer();
    let sel = st.selection.expect("selection after left inversion");
    assert!((sel.start - 6.0).abs() < 1e-9 && (sel.end - 8.0).abs() < 1e-9);

    // 3. Right edge dragged PAST left edge (8.0s -> 3.0s): inverts to [3.0, 6.0].
    assert_eq!(
        st.hit_test(Point::new(800.0, 50.0), rect),
        HitResult::SelectionEnd
    );
    let _ = st.begin_pointer(
        Point::new(800.0, 50.0),
        rect,
        Mods::default(),
        HitZone::Body,
    );
    let _ = st.update_pointer(Point::new(300.0, 50.0), rect, true);
    let _ = st.end_pointer();
    let sel = st.selection.expect("selection after right inversion");
    assert!((sel.start - 3.0).abs() < 1e-9 && (sel.end - 6.0).abs() < 1e-9);

    // 4. Escape cancel during trim restores exact pre-drag selection [3.0, 6.0].
    let _ = st.begin_pointer(
        Point::new(300.0, 50.0),
        rect,
        Mods::default(),
        HitZone::Body,
    );
    let _ = st.update_pointer(Point::new(900.0, 50.0), rect, true);
    assert_ne!(st.selection, Some(TimeSelection::new(3.0, 6.0)));
    let cancel = st.cancel_drag().expect("cancel trim");
    assert_eq!(cancel.phase, EditPhase::Cancel);
    assert_eq!(st.selection, Some(TimeSelection::new(3.0, 6.0)));
    assert!(!st.is_dragging());

    // 5. Escape cancel during playhead scrub restores exact prior playhead.
    st.playhead = 1.5;
    let _ = st.begin_pointer(
        Point::new(500.0, 10.0),
        rect,
        Mods::default(),
        HitZone::Ruler,
    );
    let _ = st.update_pointer(Point::new(750.0, 10.0), rect, true);
    assert!((st.playhead - 7.5).abs() < 1e-9);
    let cancel = st.cancel_drag().expect("cancel scrub");
    assert_eq!(cancel.phase, EditPhase::Cancel);
    assert!((st.playhead - 1.5).abs() < 1e-9);
}

#[test]
fn marker_lifecycle_snap_and_escape_rollback() {
    let rect = Rect::new(0.0, 0.0, 1000.0, 200.0);
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut st = TimelineState::new(vp);
    st.snap = SnapConfig {
        enabled: true,
        to_grid: true,
        to_markers: true,
        tolerance_px: 12.0,
    };

    let (m1, ev_add) = st.add_marker(2.0, "Intro", Tone::Accent);
    assert!(matches!(ev_add.edit, TimelineEdit::MarkerAdded { .. }));
    let (m2, _) = st.add_marker(5.0, "Drop", Tone::Success);

    // Rename & verify.
    let ren = st.rename_marker(m1, "Verse").expect("rename marker");
    assert!(matches!(ren.edit, TimelineEdit::MarkerRenamed { .. }));
    assert_eq!(st.marker(m1).expect("marker m1").label, "Verse");

    // Drag m2 slightly near m1 (2.06s is 6px from 2.0s within 12px tolerance) -> snaps to m1.
    let m2_px = st.viewport.time_to_px(5.0, rect) as f32;
    assert_eq!(
        st.hit_test(Point::new(m2_px, 20.0), rect),
        HitResult::Marker(m2)
    );
    let _ = st.begin_pointer(
        Point::new(m2_px, 20.0),
        rect,
        Mods::default(),
        HitZone::Ruler,
    );
    let _ = st.update_pointer(Point::new(206.0, 20.0), rect, false);
    assert!(matches!(
        st.active_snap(),
        Some(SnapTarget::Marker { id, .. }) if id == m1
    ));
    assert!((st.marker(m2).expect("marker m2").time - 2.0).abs() < 1e-9);

    // Escape cancel restores m2 to exact 5.0s!
    let cancel = st.cancel_drag().expect("cancel marker drag");
    assert_eq!(cancel.phase, EditPhase::Cancel);
    assert!((st.marker(m2).expect("marker m2").time - 5.0).abs() < 1e-9);
    assert!(st.active_snap().is_none());

    // Direct resolve_snap test on grid.
    let ticks = st.ticks_for(rect);
    let first_major = ticks.majors().nth(1).expect("second major tick").time;
    let res = resolve_snap(
        first_major + 0.04,
        &st.viewport,
        1000.0,
        &ticks,
        &[],
        &st.snap,
    );
    assert_eq!(res.target, Some(SnapTarget::Grid(first_major)));
    assert!((res.time - first_major).abs() < 1e-9);

    // Delete m1.
    let del = st.delete_marker(m1).expect("delete marker");
    assert!(matches!(del.edit, TimelineEdit::MarkerDeleted { id } if id == m1));
    assert!(st.marker(m1).is_none());
}

#[test]
fn morf_view_renders_and_cancels_in_both_orientations() {
    let t = Tokens::studio();
    for &orientation in &[Orientation::Horizontal, Orientation::VerticalBottomUp] {
        let mut bench = Bench::new((640.0, 240.0));
        let mut vp = TimelineViewport::new(16.0, SAMPLE_RATE).with_orientation(orientation);
        vp.time.fit_all();
        let mut state = TimelineState::new(vp);
        let _ = state.add_marker(4.0, "A", Tone::Accent);
        state.selection = Some(TimeSelection::new(2.0, 8.0));
        state.playhead = 6.0;

        let mut build = |ui: &mut morf::Ui| {
            let lanes = block(Len::Pct(100.0), Len::Pct(100.0));
            let (el, _events) = timeline_view(ui, &t, "tl", &mut state, lanes);
            el
        };
        bench.frame(Input::default(), &mut build);
        let px = bench.render(1.0);
        assert!(px.width() > 0 && px.height() > 0);
        assert!(bench.rect("tl:ruler").w > 0.0);
        assert!(bench.rect("tl:body").h > 0.0);
    }
}

#[test]
fn bench_timeline_view_drag_and_escape_do_not_clobber_between_ruler_and_body() {
    let t = Tokens::studio();
    let mut bench = Bench::new((640.0, 240.0));
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut state = TimelineState::new(vp);
    state.snap.enabled = false;
    state.selection = Some(TimeSelection::new(1.0, 3.0));
    let mut seen = Vec::new();

    // First layout pass to establish rects.
    {
        let mut build = |ui: &mut morf::Ui| {
            let lanes = block(Len::Pct(100.0), Len::Pct(100.0));
            let (el, evs) = timeline_view(ui, &t, "tl", &mut state, lanes);
            seen.extend(evs);
            el
        };
        bench.frame(Input::default(), &mut build);
    }
    let body = bench.rect("tl:body");
    let ruler = bench.rect("tl:ruler");

    // 1. Drag across body: must begin, stay active across move_held, and commit on release.
    let start_pt = morf::Vec2::new(body.x + body.w * 0.2, body.y + body.h * 0.5);
    let mid_pt = morf::Vec2::new(body.x + body.w * 0.7, body.y + body.h * 0.5);
    type Builder<'a> = dyn FnMut(&mut morf::Ui) -> morf::prelude::El + 'a;
    let run_step = |bench: &mut Bench,
                    state: &mut TimelineState,
                    seen: &mut Vec<morf_kit_timeline::TimelineEvent>,
                    f: &dyn Fn(&mut Bench, &mut Builder<'_>)| {
        let mut build = |ui: &mut morf::Ui| {
            let lanes = block(Len::Pct(100.0), Len::Pct(100.0));
            let (el, evs) = timeline_view(ui, &t, "tl", state, lanes);
            seen.extend(evs);
            el
        };
        f(bench, &mut build);
    };
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.hover(start_pt, f);
    });
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.press(start_pt, f);
    });
    assert!(state.is_dragging(), "body drag must remain active");
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.move_held(mid_pt, false, f);
    });
    assert!(
        state.is_dragging(),
        "body drag must stay active during move"
    );
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.release(mid_pt, f);
    });
    assert!(!state.is_dragging());
    let sel = state.selection.expect("selection after body drag");
    assert!((sel.start - 2.0).abs() < 1e-3 && (sel.end - 7.0).abs() < 1e-3);

    // 2. Drag across ruler: must scrub playhead without body prematurely committing.
    let r_start = morf::Vec2::new(ruler.x + ruler.w * 0.3, ruler.y + ruler.h * 0.5);
    let r_end = morf::Vec2::new(ruler.x + ruler.w * 0.8, ruler.y + ruler.h * 0.5);
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.hover(r_start, f);
    });
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.press(r_start, f);
    });
    assert!(state.is_dragging(), "ruler drag must remain active");
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.move_held(r_end, false, f);
    });
    assert!(
        state.is_dragging(),
        "ruler drag must stay active during move"
    );
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.release(r_end, f);
    });
    assert!(!state.is_dragging());
    assert!((state.playhead - 8.0).abs() < 1e-3);

    // 3. Escape cancels active body drag and restores [2.0, 7.0].
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.hover(start_pt, f);
    });
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.press(start_pt, f);
    });
    let far_pt = morf::Vec2::new(body.x + body.w * 0.9, body.y + body.h * 0.5);
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.move_held(far_pt, false, f);
    });
    run_step(&mut bench, &mut state, &mut seen, &|b, f| {
        b.key(morf::Key::Escape, f);
    });
    assert!(!state.is_dragging());
    let restored = state.selection.expect("restored selection");
    assert!(
        (restored.start - 2.0).abs() < 1e-3 && (restored.end - 7.0).abs() < 1e-3,
        "expected Escape restore to [2, 7], got {restored:?}"
    );
    assert!(seen.iter().any(|e| e.phase == EditPhase::Cancel));
}

#[test]
fn escape_while_button_held_does_not_restart_drag_or_clobber_selection() {
    let t = Tokens::studio();
    let mut bench = Bench::new((640.0, 240.0));
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut state = TimelineState::new(vp);
    state.snap.enabled = false;
    state.selection = Some(TimeSelection::new(2.0, 5.0));

    type Builder<'a> = dyn FnMut(&mut morf::Ui) -> morf::prelude::El + 'a;
    let run_step =
        |bench: &mut Bench, state: &mut TimelineState, f: &dyn Fn(&mut Bench, &mut Builder<'_>)| {
            let mut build = |ui: &mut morf::Ui| {
                let lanes = block(Len::Pct(100.0), Len::Pct(100.0));
                let (el, _evs) = timeline_view(ui, &t, "tl", state, lanes);
                el
            };
            f(bench, &mut build);
        };

    run_step(&mut bench, &mut state, &|b, f| {
        b.frame(Input::default(), f);
    });
    let body = bench.rect("tl:body");
    let start_pt = morf::Vec2::new(body.x + body.w * 0.2, body.y + body.h * 0.5);
    let far_pt = morf::Vec2::new(body.x + body.w * 0.9, body.y + body.h * 0.5);
    let after_pt = morf::Vec2::new(body.x + body.w * 0.8, body.y + body.h * 0.5);

    run_step(&mut bench, &mut state, &|b, f| {
        b.hover(start_pt, f);
    });
    run_step(&mut bench, &mut state, &|b, f| {
        b.press(start_pt, f);
    });
    run_step(&mut bench, &mut state, &|b, f| {
        b.move_held(far_pt, false, f);
    });
    // Send Escape while primary mouse button is STILL held down.
    run_step(&mut bench, &mut state, &|b, f| {
        b.frame(
            Input {
                pointer: morf::PointerInput {
                    pos: Some(far_pt),
                    down: morf::Buttons {
                        primary: true,
                        ..morf::Buttons::default()
                    },
                    ..morf::PointerInput::default()
                },
                keys: vec![morf::KeyPress {
                    key: morf::Key::Escape,
                    mods: Mods::default(),
                }],
                ..Input::default()
            },
            f,
        );
    });
    assert!(!state.is_dragging(), "Escape must cancel drag");
    let restored = state.selection.expect("restored selection after Escape");
    assert!((restored.start - 2.0).abs() < 1e-3 && (restored.end - 5.0).abs() < 1e-3);

    // Continued held motion and subsequent release MUST NOT restart drag or overwrite [2, 5].
    run_step(&mut bench, &mut state, &|b, f| {
        b.move_held(after_pt, false, f);
    });
    assert!(
        !state.is_dragging(),
        "held move after Escape must stay idle"
    );
    assert_eq!(state.selection, Some(restored));
    run_step(&mut bench, &mut state, &|b, f| {
        b.release(after_pt, f);
    });
    assert!(!state.is_dragging());
    assert_eq!(state.selection, Some(restored));
}

#[test]
fn compute_ruler_handles_non_finite_and_extreme_values_without_hanging() {
    let cfg = RulerConfig::default();
    let cases = [
        (f64::NAN, 10.0, 48_000.0, 120.0),
        (f64::INFINITY, 10.0, 48_000.0, 120.0),
        (0.0, f64::NAN, 48_000.0, 120.0),
        (0.0, f64::INFINITY, 48_000.0, 120.0),
        (1e17, 1.0, 48_000.0, 120.0),
        (0.0, 10.0, 1e308, 120.0),
        (0.0, 10.0, 48_000.0, 1e-308),
        (0.0, 10.0, 48_000.0, 1e308),
    ];
    for &unit in &[TimeUnit::Seconds, TimeUnit::Samples, TimeUnit::BeatsBars] {
        for &(start, span, sr, bpm) in &cases {
            let mut vp = TimelineViewport::new(100.0, sr)
                .with_unit(unit)
                .with_tempo(bpm, 4);
            vp.time.start = start;
            vp.time.span = span;
            let r = compute_ruler(&vp, 640.0, &cfg);
            assert!(r.ticks.len() <= cfg.max_ticks);
        }
    }
}

#[test]
fn marker_snap_tie_bias_does_not_chain_away_from_exact_hit() {
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut st = TimelineState::new(vp);
    let (m0, _) = st.add_marker(2.000, "M0", Tone::Accent);
    let _ = st.add_marker(2.004, "M1", Tone::Accent);
    let _ = st.add_marker(2.008, "M2", Tone::Accent);
    let _ = st.add_marker(2.012, "M3", Tone::Accent);

    let cfg = SnapConfig {
        enabled: true,
        to_grid: false,
        to_markers: true,
        tolerance_px: 12.0,
    };
    let empty_ticks = RulerTicks {
        unit: TimeUnit::Seconds,
        major_step_sec: 1.0,
        minor_step_sec: 0.25,
        ticks: Vec::new(),
    };
    let res = resolve_snap(2.000, &st.viewport, 1000.0, &empty_ticks, &st.markers, &cfg);
    assert_eq!(
        res.target,
        Some(SnapTarget::Marker {
            id: m0,
            time: 2.000
        }),
        "must pick exact marker m0 without chaining to nearby markers"
    );
    assert!((res.time - 2.000).abs() < 1e-12);
}

#[test]
fn hostile_inputs_never_panic_or_poison_with_nan() {
    let mut vp = TimelineViewport::new(-1.0, f64::NAN);
    vp.time.total = f64::NAN;
    vp.time.min_span = -5.0;
    vp.time.start = f64::INFINITY;
    vp.time.span = f64::NAN;
    assert!(!vp.time.zoom_at_norm(0.5, f64::NAN));
    let _ = vp.time.zoom_at_norm(0.5, 2.0);
    assert!(vp.time.start.is_finite() && vp.time.span.is_finite() && vp.time.span > 0.0);

    let mut st = TimelineState::new(vp);
    st.viewport.time.total = -10.0;
    let rect = Rect::new(0.0, 0.0, 500.0, 200.0);
    let (_, _) = st.add_marker(f64::NAN, "bad", Tone::Accent);
    assert!(
        st.begin_pointer(
            Point::new(f32::NAN, 10.0),
            rect,
            Mods::default(),
            HitZone::Body
        )
        .is_none()
    );
    assert!(
        st.update_pointer(Point::new(f32::INFINITY, 10.0), rect, false)
            .is_none()
    );
    assert!(!st.handle_wheel(
        f64::NAN,
        f64::INFINITY,
        Point::new(10.0, 10.0),
        rect,
        Mods::default(),
        HitZone::Ruler
    ));
    assert!(
        TimeSelection::new(f64::NAN, 5.0)
            .clamped(-1.0)
            .start
            .is_finite()
    );
}

#[test]
fn format_seconds_rolls_over_cleanly_at_boundaries() {
    assert_eq!(morf_kit_timeline::format_seconds(60.96, 0.1), "01:01.0");
    assert_eq!(morf_kit_timeline::format_seconds(59.96, 0.1), "01:00.0");
    assert_eq!(
        morf_kit_timeline::format_seconds(3599.96, 0.1),
        "01:00:00.0"
    );
    assert_eq!(morf_kit_timeline::format_seconds(0.9999, 0.001), "1.000s");
}

#[test]
fn odd_time_signatures_and_sub_16th_beats_produce_unique_aligned_labels() {
    let cfg = RulerConfig::default();
    for &bpb in &[3_u32, 5, 7] {
        let mut vp = TimelineViewport::new(600.0, SAMPLE_RATE)
            .with_unit(TimeUnit::BeatsBars)
            .with_tempo(120.0, bpb);
        for &span in &[0.02, 0.1, 0.5, 2.0, 8.0, 32.0, 128.0] {
            vp.time.start = 0.0;
            vp.time.span = span;
            let r = compute_ruler(&vp, 640.0, &cfg);
            let major_beats = r.major_step_sec * (vp.bpm / 60.0);
            if major_beats > 1.0 + 1e-6 && major_beats < f64::from(bpb) - 1e-6 {
                let step_u = major_beats.round() as u32;
                assert!(
                    bpb.is_multiple_of(step_u),
                    "beat step {major_beats} does not divide {bpb}/4"
                );
            }
            let labels: Vec<&str> = r.majors().filter_map(|t| t.label.as_deref()).collect();
            for pair in labels.windows(2) {
                assert_ne!(
                    pair[0], pair[1],
                    "duplicate adjacent beat labels in {bpb}/4 span={span}: {labels:?}"
                );
            }
        }
    }
}

#[test]
fn delete_key_removes_selected_marker_when_focused_after_pointer_moves_away() {
    let t = Tokens::studio();
    let mut bench = Bench::new((640.0, 240.0));
    let mut vp = TimelineViewport::new(10.0, SAMPLE_RATE);
    vp.time.fit_all();
    let mut state = TimelineState::new(vp);
    let (mid, _) = state.add_marker(5.0, "Drop", Tone::Accent);

    type Builder<'a> = dyn FnMut(&mut morf::Ui) -> morf::prelude::El + 'a;
    let run_step =
        |bench: &mut Bench, state: &mut TimelineState, f: &dyn Fn(&mut Bench, &mut Builder<'_>)| {
            let mut build = |ui: &mut morf::Ui| {
                let lanes = block(Len::Pct(100.0), Len::Pct(100.0));
                let (el, _evs) = timeline_view(ui, &t, "tl", state, lanes);
                el
            };
            f(bench, &mut build);
        };

    run_step(&mut bench, &mut state, &|b, f| {
        b.frame(Input::default(), f);
    });
    let ruler = bench.rect("tl:ruler");
    let marker_pt = morf::Vec2::new(ruler.x + ruler.w * 0.5, ruler.y + ruler.h * 0.5);
    let away_pt = morf::Vec2::new(ruler.x + 10.0, ruler.y + ruler.h + 120.0);

    // Click marker to select and focus ruler, then move pointer away before pressing Delete.
    run_step(&mut bench, &mut state, &|b, f| {
        b.click(marker_pt, f);
    });
    run_step(&mut bench, &mut state, &|b, f| {
        b.hover(away_pt, f);
    });
    run_step(&mut bench, &mut state, &|b, f| {
        b.key(morf::Key::Delete, f);
    });
    assert!(
        state.marker(mid).is_none(),
        "Delete must remove selected marker while ruler remains focused"
    );
}
