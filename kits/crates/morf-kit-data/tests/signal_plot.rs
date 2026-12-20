//! Unit and geometry tests for `morf_kit_data::signal_plot`.

use morf::geometry::Point;
use morf::prelude::{Color, Draw, Font, PaintCmd, Rect, row};
use morf::{DrawText, DrawTextAlign};
use morf_kit::testing::{Bench, pixel};
use morf_kit_data::signal_plot::{
    KeyframePin, Plot, PlotFrame, PlotMarks, PlotView, RULER, SignalPlotStyle, bounds,
    keyframe_hit_x, keyframe_segment_at, round_box_at, signal_plot, wave_stops_25,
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

const BARLOW_REGULAR: &[u8] = include_bytes!("../assets/Barlow-Regular-latin.ttf");

fn test_plot_style() -> SignalPlotStyle {
    let font = Font::from_bytes("Barlow", BARLOW_REGULAR).expect("bundled Barlow font parses");
    SignalPlotStyle {
        plot: Color::from_rgba8(18, 20, 26, 255),
        panel: Color::from_rgba8(28, 31, 40, 255),
        ink1: Color::from_rgba8(240, 242, 248, 255),
        ink2: Color::from_rgba8(170, 178, 194, 255),
        accent: Color::from_rgba8(96, 180, 255, 255),
        wave_stops: None,
        font: font.clone(),
        symbols: font,
        corner: 6.0,
        border: Color::from_rgba8(60, 66, 80, 255),
        border_width: 1.0,
    }
}

fn collect_draws(commands: &[PaintCmd]) -> (Vec<&DrawText>, usize) {
    fn walk<'a>(draws: &'a [Draw], texts: &mut Vec<&'a DrawText>, fills: &mut usize) {
        for draw in draws {
            match draw {
                Draw::Text(t) => texts.push(t),
                Draw::Fill { .. } => *fills += 1,
                Draw::Clip { ops, .. }
                | Draw::ClipRounded { ops, .. }
                | Draw::ClipPath { ops, .. } => walk(ops, texts, fills),
                _ => {}
            }
        }
    }
    let mut texts = Vec::new();
    let mut fills = 0usize;
    for cmd in commands {
        match cmd {
            PaintCmd::Draw(d) => walk(std::slice::from_ref(d), &mut texts, &mut fills),
            PaintCmd::Draws { draws, .. } => walk(draws, &mut texts, &mut fills),
            _ => {}
        }
    }
    (texts, fills)
}

#[test]
fn signal_plot_emits_draw_text_without_vector_outline_fallback() {
    let style = test_plot_style();
    let pad = 16.0;

    // Baseline plot with knots and curve only (no text labels, no badge, no readout).
    let mut bench_base = Bench::new((640.0, 320.0));
    bench_base.frame(Default::default(), &mut |_| {
        let plot = Plot {
            points: vec![[0.15, 0.7], [0.5, 0.35], [0.85, 0.6]],
            evaluate: Box::new(|t| 0.5 + 0.2 * (t * std::f32::consts::TAU).sin()),
            ..Plot::default()
        };
        row([signal_plot("plot", style.clone(), plot)]).pad(pad)
    });
    let (base_texts, base_fills) = collect_draws(&bench_base.ui.scene().commands);
    assert!(
        base_texts.is_empty(),
        "plot without labels/readout/badges should emit 0 Draw::Text items"
    );

    // Full plot with X-axis ruler labels, Y-axis ticks, symbol badge ('A') + phase badge ('Φ'),
    // and an active readout pill.
    let mut bench_full = Bench::new((640.0, 320.0));
    bench_full.frame(Default::default(), &mut |_| {
        let plot = Plot {
            points: vec![[0.15, 0.7], [0.5, 0.35], [0.85, 0.6]],
            evaluate: Box::new(|t| 0.5 + 0.2 * (t * std::f32::consts::TAU).sin()),
            x_ticks: vec![
                (0.0, "0 ms".to_string()),
                (0.5, "50 ms".to_string()),
                (1.0, "100 ms".to_string()),
            ],
            y_ticks: vec![(0.25, "-12 dB".to_string()), (0.75, "+6 dB".to_string())],
            marks: PlotMarks {
                locked: vec![(0, 'A'), (1, 'Φ')],
                readout_at: Some((Point::new(300.0, 140.0), "52.4 ms · +3.2 dB".to_string())),
                ..PlotMarks::default()
            },
            ..Plot::default()
        };
        row([signal_plot("plot", style.clone(), plot)]).pad(pad)
    });
    let plot_rect = bench_full.rect("plot");
    assert!(
        plot_rect.x >= pad - 0.5 && plot_rect.y >= pad - 0.5,
        "plot should sit at padded origin: {plot_rect:?}"
    );
    let (texts, full_fills) = collect_draws(&bench_full.ui.scene().commands);

    // Exact Draw::Fill delta proves ZERO text paths fell back to vector outline fills:
    // - 3 X-axis ruler labels: 0 extra fills
    // - 2 Y-axis tick pills:   2 extra fills (pill backgrounds only)
    // - 2 locked badges:       2 extra fills (badge circles only; 'A' is Draw::Text, 'Φ' is stroke+line)
    // - 1 readout pill:        3 extra fills (2 shadow boxes + 1 pill background)
    let expected_extra_fills = 2 + 2 + 3;
    assert_eq!(
        full_fills - base_fills,
        expected_extra_fills,
        "extra Draw::Fill count must match geometric shapes only (zero outline text fills)"
    );

    let find = |needle: &str| -> &DrawText {
        texts
            .iter()
            .copied()
            .find(|t| t.text == needle)
            .unwrap_or_else(|| panic!("missing Draw::Text for {needle:?}; got {texts:?}"))
    };

    // 1. X-axis ruler labels live strictly inside the top ruler strip above the ticks.
    for lbl in ["0 ms", "50 ms", "100 ms"] {
        let dt = find(lbl);
        assert_eq!(dt.size_px, 9.0);
        assert!(dt.font.is_some(), "ruler label {lbl:?} must carry DrawFont");
        assert!(
            dt.rect.x >= plot_rect.x + 1.5
                && dt.rect.x + dt.rect.w <= plot_rect.x + plot_rect.w - 1.5,
            "ruler label {lbl:?} clipped horizontally: {:?} vs {plot_rect:?}",
            dt.rect
        );
        assert!(
            dt.rect.y >= plot_rect.y && dt.rect.y + dt.rect.h <= plot_rect.y + RULER,
            "ruler label {lbl:?} outside ruler strip: {:?} vs {plot_rect:?}",
            dt.rect
        );
        assert!(
            dt.ink_bounds().is_some(),
            "ruler label {lbl:?} must produce finite ink bounds"
        );
    }

    // 2. Y-axis ticks live inside the plot body below the ruler.
    for lbl in ["-12 dB", "+6 dB"] {
        let dt = find(lbl);
        assert_eq!(dt.size_px, 9.0);
        assert!(dt.font.is_some(), "y-tick {lbl:?} must carry DrawFont");
        assert!(
            dt.rect.x >= plot_rect.x
                && dt.rect.x + dt.rect.w <= plot_rect.x + plot_rect.w
                && dt.rect.y >= plot_rect.y + RULER - 1.0
                && dt.rect.y + dt.rect.h <= plot_rect.y + plot_rect.h,
            "y-tick {lbl:?} clipped against plot bounds: {:?} vs {plot_rect:?}",
            dt.rect
        );
    }

    // 3. Symbol badge 'A' emits Draw::Text centered on its badge; phase badge 'Φ' uses vector icon.
    let badge_a = find("A");
    assert_eq!(badge_a.size_px, 12.0);
    assert_eq!(badge_a.align, DrawTextAlign::Center);
    assert!(badge_a.font.is_some());
    assert!(
        badge_a.rect.w >= 16.0 && (badge_a.rect.h - 16.0).abs() < 1e-3,
        "symbol badge box should span 16px circle diameter: {:?}",
        badge_a.rect
    );
    assert!(
        !texts.iter().any(|t| t.text == "Φ"),
        "phase badge should keep its dedicated vector circle+slash icon"
    );

    // 4. Readout pill emits centered 11px Draw::Text clamped inside the plot area.
    let readout = find("52.4 ms · +3.2 dB");
    assert_eq!(readout.size_px, 11.0);
    assert_eq!(readout.align, DrawTextAlign::Center);
    assert!(readout.font.is_some());
    assert!(
        readout.rect.x >= plot_rect.x + 2.0
            && readout.rect.x + readout.rect.w <= plot_rect.x + plot_rect.w - 2.0
            && readout.rect.y >= plot_rect.y + RULER + 3.0
            && readout.rect.y + readout.rect.h <= plot_rect.y + plot_rect.h - 2.0,
        "readout pill clipped: {:?} vs {plot_rect:?}",
        readout.rect
    );
    let readout_rect = readout.rect;
    assert_eq!(
        texts.len(),
        7,
        "expected 3 x-ticks + 2 y-ticks + 1 symbol badge + 1 readout = 7 Draw::Text items"
    );

    // Fractional-DPI CPU render produces visible lit glyph pixels inside the readout pill.
    let scale = 1.25_f32;
    let px = bench_full.render(scale);
    let bg = style.panel.mix(style.ink1, 0.032).to_srgb_rgba8();
    let x0 = ((readout_rect.x + 4.0) * scale).floor() as u32;
    let x1 = ((readout_rect.x + readout_rect.w - 4.0) * scale).ceil() as u32;
    let y0 = ((readout_rect.y + 2.0) * scale).floor() as u32;
    let y1 = ((readout_rect.y + readout_rect.h - 2.0) * scale).ceil() as u32;
    let mut lit_glyph_pixels = 0usize;
    for py in y0..=y1 {
        for pxx in x0..=x1 {
            let p = pixel(&px, pxx as f32, py as f32);
            if p[0].abs_diff(bg[0]) > 40 || p[1].abs_diff(bg[1]) > 40 || p[2].abs_diff(bg[2]) > 40 {
                lit_glyph_pixels += 1;
            }
        }
    }
    assert!(
        lit_glyph_pixels > 20,
        "readout pill Draw::Text must render visible glyphs at {scale}x DPI (found {lit_glyph_pixels} lit pixels)"
    );
}

#[test]
fn signal_plot_knot_label_readout_flips_below_top_and_clamps_edges() {
    let style = test_plot_style();
    let mut bench = Bench::new((420.0, 220.0));
    bench.frame(Default::default(), &mut |_| {
        // Knot at top-right corner triggers both top flip_below and right-edge clamping.
        let plot = Plot {
            points: vec![[0.0, 0.5], [1.0, 1.0]],
            evaluate: Box::new(|t| 0.5 + 0.5 * t),
            marks: PlotMarks {
                label: Some((1, "100.0 ms · 0.0 dB".to_string())),
                ..PlotMarks::default()
            },
            ..Plot::default()
        };
        row([signal_plot("plot", style.clone(), plot)])
    });
    let plot_rect = bench.rect("plot");
    let (texts, _) = collect_draws(&bench.ui.scene().commands);
    assert_eq!(texts.len(), 1);
    let dt = texts[0];
    assert_eq!(dt.text, "100.0 ms · 0.0 dB");
    assert!(
        dt.rect.x >= plot_rect.x + 2.0 && dt.rect.x + dt.rect.w <= plot_rect.x + plot_rect.w - 2.0,
        "right-edge knot label must clamp inside plot width: {:?} vs {plot_rect:?}",
        dt.rect
    );
    assert!(
        dt.rect.y >= plot_rect.y + RULER + 3.0
            && dt.rect.y + dt.rect.h <= plot_rect.y + plot_rect.h - 2.0,
        "top-edge knot label must flip below knot without clipping ruler or bottom: {:?} vs {plot_rect:?}",
        dt.rect
    );
}
