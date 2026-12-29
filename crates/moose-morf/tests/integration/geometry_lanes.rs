//! Oracle tests for GPU Geometry Lanes promotion and bounded transient eviction in `GpuSceneEncoder`:
//! - Animated unkeyed draws route through the per-frame inline style ring with 0 `RecordArena` growth
//!   and flat slab memory across 2,000 frames.
//! - Repeated static unkeyed draws promote to `RecordArena` on frame 3.
//! - Keyed static drawings promote directly to `RecordArena` on frame 0.

use std::sync::Arc;

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, FillRule, Join, Paint, Path, StrokeStyle};
use morf::{KeyedSpan, PaintCmd, ResolvedScene};

fn animated_wave_path(phase: f32) -> Draw {
    let mut p = Path::new();
    p.move_to(Point::new(10.0, 60.0));
    for i in 1..24 {
        let x = 10.0 + i as f32 * 8.0;
        let y = 60.0 + (phase + i as f32 * 0.4).sin() * 28.0;
        p.line_to(Point::new(x, y));
    }
    Draw::Stroke {
        path: p,
        paint: Paint::Solid([0.2, 0.85, 0.65, 1.0]),
        style: StrokeStyle {
            width: 2.0,
            cap: Cap::Round,
            join: Join::Round,
            ..StrokeStyle::default()
        },
    }
}

fn static_star_draw() -> Draw {
    let mut p = Path::new();
    p.move_to(Point::new(40.0, 10.0));
    p.line_to(Point::new(52.0, 38.0));
    p.line_to(Point::new(82.0, 38.0));
    p.line_to(Point::new(58.0, 56.0));
    p.line_to(Point::new(66.0, 84.0));
    p.line_to(Point::new(40.0, 66.0));
    p.line_to(Point::new(14.0, 84.0));
    p.line_to(Point::new(22.0, 56.0));
    p.line_to(Point::new(2.0, 38.0));
    p.line_to(Point::new(28.0, 38.0));
    p.close();
    Draw::Fill {
        path: p,
        paint: Paint::Solid([0.9, 0.35, 0.25, 1.0]),
        rule: FillRule::NonZero,
    }
}

#[test]
fn animated_unkeyed_paths_keep_record_arena_flat_across_2000_frames() {
    let mut enc = GpuSceneEncoder::new();
    enc.set_persistent_records(true);

    let mut peak_cached = 0usize;
    for f in 0..2000usize {
        let draw = animated_wave_path(f as f32 * 0.13);
        let scene = ResolvedScene {
            commands: vec![PaintCmd::Draw(draw)],
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
        };
        enc.encode(&scene, 1.0, [320, 160], None);
        assert!(enc.is_complete());
        assert_eq!(
            enc.record_arena().tail(),
            0,
            "frame {f}: animated unkeyed path must never allocate persistent RecordArena slots"
        );
        assert_eq!(
            enc.record_arena().pending_bytes(),
            0,
            "frame {f}: animated unkeyed path must stage 0 persistent bytes"
        );
        assert!(
            !enc.prims().is_empty(),
            "frame {f}: must still emit inline primitives"
        );
        peak_cached = peak_cached.max(enc.live_cached_geo_count());
    }

    assert!(
        peak_cached <= 16,
        "budgeted transient eviction must prevent 600-frame slab sawtooth (peak={peak_cached})"
    );
}

#[test]
fn static_unkeyed_promotes_on_frame_3_and_keyed_promotes_immediately() {
    let mut enc = GpuSceneEncoder::new();
    enc.set_persistent_records(true);

    let star = static_star_draw();
    let unkeyed_scene = ResolvedScene {
        commands: vec![PaintCmd::Draw(star.clone())],
        node_count: 1,
        keyed: Vec::new(),
        groups: Vec::new(),
    };

    // Frames 1 & 2: stays in per-frame inline ring (0 RecordArena tail).
    enc.encode(&unkeyed_scene, 1.0, [200, 200], None);
    assert_eq!(enc.record_arena().tail(), 0, "frame 1 must stay inline");
    enc.encode(&unkeyed_scene, 1.0, [200, 200], None);
    assert_eq!(enc.record_arena().tail(), 0, "frame 2 must stay inline");

    // Frame 3: 3 identical frames -> promotes to persistent RecordArena!
    enc.encode(&unkeyed_scene, 1.0, [200, 200], None);
    let tail_after_promote = enc.record_arena().tail();
    assert!(
        tail_after_promote > 0,
        "frame 3 must promote repeated static unkeyed draw to RecordArena"
    );
    assert!(enc.record_arena().pending_bytes() > 0);
    enc.records_sent();

    // Frame 4: already promoted -> 0 pending bytes!
    enc.encode(&unkeyed_scene, 1.0, [200, 200], None);
    assert_eq!(enc.record_arena().pending_bytes(), 0);
    assert_eq!(enc.record_arena().tail(), tail_after_promote);

    // Keyed static drawing promotes immediately on its very first frame.
    let mut enc_keyed = GpuSceneEncoder::new();
    enc_keyed.set_persistent_records(true);
    let keyed_scene = ResolvedScene {
        commands: vec![PaintCmd::Draws {
            draws: Arc::from(vec![star]),
            offset: [12.0, 14.0],
        }],
        node_count: 1,
        keyed: vec![KeyedSpan {
            drawing: 99,
            start: 0,
            len: 1,
        }],
        groups: Vec::new(),
    };
    enc_keyed.encode(&keyed_scene, 1.0, [200, 200], None);
    assert!(
        enc_keyed.record_arena().tail() > 0,
        "keyed static drawing must promote immediately on frame 0"
    );
}

/// Regression (Blocker 4): A real `morf::Ui` + unkeyed `canvas(...)` scene must NOT emit a
/// `KeyedSpan` that bypasses `PROMOTE_AFTER_FRAMES = 3`:
/// - Across 200 animated frames, `record_arena().tail()` stays `0` (inline ring only).
/// - Once the draw holds steady for 3 identical frames, it automatically promotes to `RecordArena`.
#[test]
fn real_ui_unkeyed_canvas_stays_inline_while_animating_and_promotes_when_static() {
    use morf::prelude::*;
    use morf::raw::*;

    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(240.0, 160.0);
    let mut enc = GpuSceneEncoder::new();
    enc.set_persistent_records(true);

    let needle_draw = |norm: f32| {
        let ang = -2.3 + 4.6 * norm;
        let mut p = Path::new();
        p.move_to(Point::new(60.0 + ang.sin() * 9.0, 60.0 - ang.cos() * 9.0));
        p.line_to(Point::new(60.0 + ang.sin() * 51.0, 60.0 - ang.cos() * 51.0));
        vec![Draw::stroke(
            p,
            Paint::Solid(Color::from_rgb8(120, 205, 255).to_linear_rgba().to_array()),
            StrokeStyle {
                width: 2.5,
                cap: Cap::Round,
                join: Join::Round,
                ..StrokeStyle::default()
            },
        )]
    };

    // Frame 0: mount an unkeyed canvas inside a real Ui tree.
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    ui.end_frame(
        col([canvas(needle_draw(0.1)).size(120.0, 120.0)])
            .pad(16.0)
            .size(240.0, 160.0),
    );
    enc.encode(ui.scene(), 1.0, [240, 160], None);
    enc.records_sent();
    assert_eq!(
        enc.record_arena().tail(),
        0,
        "animated unkeyed canvas must NOT emit a KeyedSpan that immediately allocates RecordArena"
    );

    // 200 consecutive animated frames: RecordArena tail stays strictly 0!
    for f in 1..=200usize {
        let norm = (f as f32 * 0.0049).fract();
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        ui.end_frame(
            col([canvas(needle_draw(norm)).size(120.0, 120.0)])
                .pad(16.0)
                .size(240.0, 160.0),
        );
        enc.encode(ui.scene(), 1.0, [240, 160], None);
        enc.records_sent();
        assert_eq!(
            enc.record_arena().tail(),
            0,
            "frame {f}: animated unkeyed canvas must stay in the inline style ring"
        );
    }

    // Hold the final angle static for 2 more frames (total 3 identical frames) -> promotes!
    enc.encode(ui.scene(), 1.0, [240, 160], None);
    assert_eq!(
        enc.record_arena().tail(),
        0,
        "2nd identical frame stays inline"
    );
    enc.encode(ui.scene(), 1.0, [240, 160], None);
    assert!(
        enc.record_arena().tail() > 0,
        "3rd identical static frame of unkeyed canvas must promote to RecordArena"
    );
}

/// Regression (Hardening 1): Even when > 32 distinct transient unkeyed paths are emitted every frame
/// (e.g. a dense multi-band analyzer), proportional budgeted eviction keeps `live_cached_geo_count`
/// strictly bounded across 300 frames rather than leaking unboundedly.
#[test]
fn dense_transient_unkeyed_draws_exceeding_base_budget_stay_bounded() {
    let mut enc = GpuSceneEncoder::new();
    enc.set_persistent_records(true);

    let per_frame = 64usize;
    let mut max_live = 0usize;
    for f in 0..300usize {
        let draws: Vec<Draw> = (0..per_frame)
            .map(|k| {
                let phase = (f as f32 * 0.05) + (k as f32 * 0.13);
                animated_wave_path(phase)
            })
            .collect();
        let scene = ResolvedScene {
            commands: vec![PaintCmd::Draws {
                draws: Arc::from(draws),
                offset: [0.0, 0.0],
            }],
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
        };
        enc.encode(&scene, 1.0, [320, 260], None);
        enc.records_sent();
        max_live = max_live.max(enc.live_cached_geo_count());
    }
    assert_eq!(enc.record_arena().tail(), 0);
    // Steady-state bound with TRANSIENT_KEEP_FRAMES=8 and 64 draws/frame is ~9*64 = 576 entries
    // (whereas a fixed budget of 32/frame would have leaked to ~9,600+ live entries!).
    assert!(
        max_live < 900,
        "proportional budgeted eviction must bound >32 transient draws/frame (max_live={max_live})"
    );
}
