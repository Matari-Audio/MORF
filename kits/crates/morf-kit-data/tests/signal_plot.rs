//! Unit and geometry tests for `morf_kit_data::signal_plot`.

use morf::geometry::Point;
use morf::prelude::{Color, Rect};
use morf_kit_data::signal_plot::{
    KeyframePin, PlotFrame, PlotView, bounds, keyframe_hit_x, keyframe_segment_at, round_box_at,
    wave_stops_25,
};

#[test]
fn waveform_column_at_edit_end_keeps_the_interpolated_value_with_a_tail() {
    let samples = [0.0, 0.2, -0.7, 0.4, 0.0];
    assert_eq!(bounds(&samples, 2.0, 2.0), (-0.7, -0.7));
    assert_eq!(bounds(&samples, 1.0, 3.0), (-0.7, 0.4));
}

#[test]
fn catmull_rom_deep_zoom_reconstructs_smooth_crest_and_clamps_boundaries() {
    let samples = [0.0, 1.0, 0.0, -1.0, 0.0];
    let (lo, hi) = bounds(&samples, 1.5, 1.5);
    assert!((lo - 0.625).abs() < 1e-5);
    assert!((hi - 0.625).abs() < 1e-5);
    let (head_lo, head_hi) = bounds(&samples, 0.0, 0.5);
    assert!((head_lo - 0.0).abs() < 1e-5);
    assert!(head_hi > 0.5);
    let (tail_lo, tail_hi) = bounds(&samples, 4.0, 4.5);
    assert_eq!((tail_lo, tail_hi), (0.0, 0.0));
}

#[test]
fn wave_stops_25_walks_oklch_with_transient_strike_boost() {
    let c0 = Color::oklch(0.68, 0.16, 210.0);
    let c1 = Color::oklch(0.66, 0.18, 310.0);
    let c2 = Color::oklch(0.70, 0.17, 35.0);
    let stops = wave_stops_25([c0, c1, c2], 0.94);
    assert_eq!(stops.len(), 25);
    assert!((stops[0].0 - 0.0).abs() < 1e-6);
    assert!((stops[24].0 - 1.0).abs() < 1e-6);
    assert!(stops[0].1.0.l > c0.0.l);
    assert!(stops[0].1.0.c > c0.0.c);
    assert!((stops[24].1.0.l - c2.0.l).abs() < 1e-3);
}

#[test]
fn round_box_at_preserves_outer_bounds() {
    let p = round_box_at(Point::new(10.0, 20.0), Point::new(90.0, 40.0), 6.0);
    let b = p.bounds();
    assert!((b.x - 10.0).abs() < 1e-3);
    assert!((b.y - 20.0).abs() < 1e-3);
    assert!((b.w - 80.0).abs() < 1e-3);
    assert!((b.h - 20.0).abs() < 1e-3);
}

#[test]
fn keyframe_hit_and_segment_align_pixel_for_pixel_with_warped_plot_frame() {
    let rect = Rect::new(0.0, 0.0, 620.0, 28.0);
    let view = PlotView {
        bend: 0.35,
        time: [0.1, 0.85],
        value: [0.0, 1.0],
        ..PlotView::default()
    };
    let pins = [
        KeyframePin {
            at: 0.0,
            active: false,
            energy: 1.0,
            bend: 0.0,
        },
        KeyframePin {
            at: 0.24,
            active: true,
            energy: 0.65,
            bend: 0.4,
        },
        KeyframePin {
            at: 0.72,
            active: false,
            energy: 0.25,
            bend: -0.25,
        },
    ];
    let frame = PlotFrame::new(rect, view);
    let px0 = frame.point([pins[0].at, 0.0]).x;
    let px1 = frame.point([pins[1].at, 0.0]).x;
    let px2 = frame.point([pins[2].at, 0.0]).x;
    let (t, hit) = keyframe_hit_x(rect, view, px1 + 3.0, &pins, 8.0);
    assert_eq!(hit, Some(1));
    let (exact_t, exact_hit) = keyframe_hit_x(rect, view, px1, &pins, 8.0);
    assert_eq!(exact_hit, Some(1));
    assert!((exact_t - pins[1].at).abs() < 1e-4);
    assert!(t > pins[1].at);

    assert_eq!(keyframe_segment_at(rect, view, &pins, px1, 8.0), None);
    assert_eq!(keyframe_segment_at(rect, view, &pins, px1 + 7.5, 8.0), None);
    assert_eq!(
        keyframe_segment_at(rect, view, &pins, 0.5 * (px0 + px1), 8.0),
        Some(0)
    );
    assert_eq!(
        keyframe_segment_at(rect, view, &pins, 0.5 * (px1 + px2), 8.0),
        Some(1)
    );
    assert_eq!(
        keyframe_segment_at(rect, view, &pins, px2 + 12.0, 8.0),
        None
    );
}

#[test]
fn value_bend_is_exact_bijection_and_closest_on_curve_catches_vertical_cliffs() {
    let rect = Rect::new(0.0, 0.0, 700.0, 420.0);
    let view = PlotView {
        bend: 0.45,
        value_bend: 0.65,
        time: [0.05, 0.92],
        value: [0.1, 0.95],
    };
    let frame = PlotFrame::new(rect, view);
    for &[t, v] in &[[0.08, 0.12], [0.25, 0.5], [0.6, 0.714], [0.9, 0.93]] {
        let p = frame.point([t, v]);
        let back = frame.value_at(p);
        assert!((back[0] - t).abs() < 1e-4, "t mismatch: {back:?} vs {t}");
        assert!((back[1] - v).abs() < 1e-4, "v mismatch: {back:?} vs {v}");
    }

    // Near-vertical cliff (dt = 0.0002, full height drop 1.0 -> 0.0) hit-tested 4 px to the right at mid-height.
    let pts = [[0.0, 1.0], [0.0002, 0.0], [1.0, 0.0]];
    let eval = |t: f32| {
        if t <= 0.0002 {
            1.0 - (t / 0.0002).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let mid_cliff = frame.point([0.0001, 0.5]);
    let target = Point::new(mid_cliff.x + 4.0, mid_cliff.y);
    let hit = frame
        .closest_on_curve(&pts, eval, target, 11.5)
        .expect("must hit steep vertical cliff within 11.5 px");
    assert_eq!(hit.0, 0);
    assert!(
        (hit.3 - 4.0).abs() < 0.75,
        "perpendicular distance to vertical cliff should be ~4 px, got {}",
        hit.3
    );
}
