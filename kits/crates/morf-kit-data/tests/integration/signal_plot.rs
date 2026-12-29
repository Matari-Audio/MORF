//! Unit and geometry tests for `morf_kit_data::signal_plot`.

use std::sync::Arc;

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{
    Button, Buttons, Color, Font, Mods, PointerInput, Rect, Vec2, block, col, row,
};
use morf::raw::{Draw, PaintCmd};
use morf::{DrawText, DrawTextAlign};
use morf_kit::Tokens;
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit_data::scope::column;
use morf_kit_data::signal_plot::{
    DEFAULT_MIN_HEIGHT, DEFAULT_PLAYHEAD_TRAIL_ALPHA, DEFAULT_WAVE_OPACITY, Plot, PlotFrame,
    PlotMarks, PlotSignal, PlotView, RULER, SignalPlotStyle, round_box_at, signal_plot,
    signal_plot_comet_key, signal_plot_hud_key, signal_plot_trace_key, wave_stops_25,
};
use morf_kit_data::{
    FilmstripAction, KEYFRAME_FILMSTRIP_H, KeyframeThumb, filmstrip_card_rect,
    filmstrip_card_rect_warped, keyframe_filmstrip, keyframe_filmstrip_warped,
};

#[test]
fn waveform_column_at_edit_end_keeps_the_interpolated_value_with_a_tail() {
    let samples = [0.0, 0.2, -0.7, 0.4, 0.0];
    assert_eq!(column(&samples, 2.0, 2.0)[..2], [-0.7, -0.7]);
    assert_eq!(column(&samples, 1.0, 3.0)[..2], [-0.7, 0.4]);
}

#[test]
fn catmull_rom_deep_zoom_reconstructs_smooth_crest_and_clamps_boundaries() {
    let samples = [0.0, 1.0, 0.0, -1.0, 0.0];
    let [lo, hi, ..] = column(&samples, 1.5, 1.5);
    assert!((lo - 0.625).abs() < 1e-5);
    assert!((hi - 0.625).abs() < 1e-5);
    let [head_lo, head_hi, ..] = column(&samples, 0.0, 0.5);
    assert!((head_lo - 0.0).abs() < 1e-5);
    assert!(head_hi > 0.5);
    let [tail_lo, tail_hi, ..] = column(&samples, 4.0, 4.5);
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

const BARLOW_REGULAR: &[u8] = include_bytes!("../../assets/Barlow-Regular-latin.ttf");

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

fn collect_draws(commands: &[PaintCmd]) -> (Vec<DrawText>, usize) {
    fn walk(draws: &[Draw], offset: [f32; 2], texts: &mut Vec<DrawText>, fills: &mut usize) {
        for draw in draws {
            match draw {
                Draw::Text(t) => {
                    let mut shifted = (**t).clone();
                    shifted.rect.x += offset[0];
                    shifted.rect.y += offset[1];
                    if let Some(clip) = &mut shifted.clip {
                        clip.x += offset[0];
                        clip.y += offset[1];
                    }
                    texts.push(shifted);
                }
                Draw::Fill { .. } => *fills += 1,
                Draw::Clip { ops, .. }
                | Draw::ClipRounded { ops, .. }
                | Draw::ClipPath { ops, .. } => walk(ops, offset, texts, fills),
                _ => {}
            }
        }
    }
    let mut texts = Vec::new();
    let mut fills = 0usize;
    for cmd in commands {
        match cmd {
            PaintCmd::Draw(d) => walk(std::slice::from_ref(d), [0.0, 0.0], &mut texts, &mut fills),
            PaintCmd::Draws { draws, offset } => walk(draws, *offset, &mut texts, &mut fills),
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
    let dt = &texts[0];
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

#[test]
fn signal_plot_defaults_layer_order_and_opacity_scaling() {
    let p = Plot::default();
    assert!((p.wave_opacity - DEFAULT_WAVE_OPACITY).abs() < 1e-6);
    assert!((DEFAULT_WAVE_OPACITY - 0.34).abs() < 1e-6);
    assert!((p.playhead_trail_alpha - DEFAULT_PLAYHEAD_TRAIL_ALPHA).abs() < 1e-6);
    assert!((DEFAULT_PLAYHEAD_TRAIL_ALPHA - 0.06).abs() < 1e-6);

    let samples: Arc<Vec<f32>> = Arc::new(vec![1.0; 256]);
    let mk_plot = |wave_opacity: f32, playhead_trail_alpha: f32| {
        Plot {
            points: vec![[0.0, 0.2], [1.0, 0.2]],
            evaluate: Box::new(|_| 0.2),
            signal: Some(PlotSignal::Wave {
                samples: samples.clone(),
                side: None,
                duration: 1.0,
                reference: None,
            }),
            head: Some(0.5),
            ..Plot::default()
        }
        .with_wave_opacity(wave_opacity)
        .with_playhead_trail_alpha(playhead_trail_alpha)
    };

    // Layer ordering: [waveform, trace, comet] so playhead line & dot render above curve stroke.
    let built = signal_plot(
        "sig",
        test_plot_style(),
        mk_plot(DEFAULT_WAVE_OPACITY, DEFAULT_PLAYHEAD_TRAIL_ALPHA),
    );
    assert_eq!(built.children.len(), 3);
    assert_eq!(built.children[0].id, Some(morf::Id::of("sig::waveform")));
    assert_eq!(built.children[1].id, Some(morf::Id::of("sig")));
    assert_eq!(built.children[2].id, Some(morf::Id::of("sig::comet")));

    // Default wave_opacity (0.34) renders noticeably dimmer than wave_opacity (1.0).
    let mut b_dim = Bench::new((240.0, 140.0));
    let samples_dim = samples.clone();
    b_dim.frame(Default::default(), &mut |_| {
        signal_plot(
            "sig",
            test_plot_style(),
            Plot {
                signal: Some(PlotSignal::Wave {
                    samples: samples_dim.clone(),
                    side: None,
                    duration: 1.0,
                    reference: None,
                }),
                head: None,
                ..Plot::default()
            }
            .with_wave_opacity(0.34),
        )
        .h(140.0)
    });
    let mut b_full = Bench::new((240.0, 140.0));
    let samples_full = samples.clone();
    b_full.frame(Default::default(), &mut |_| {
        signal_plot(
            "sig",
            test_plot_style(),
            Plot {
                signal: Some(PlotSignal::Wave {
                    samples: samples_full.clone(),
                    side: None,
                    duration: 1.0,
                    reference: None,
                }),
                head: None,
                ..Plot::default()
            }
            .with_wave_opacity(1.0),
        )
        .h(140.0)
    });
    let px_dim = pixel(&b_dim.render(1.0), 120.0, 50.0);
    let px_full = pixel(&b_full.render(1.0), 120.0, 50.0);
    assert!(
        px_dim[2] < px_full[2],
        "wave_opacity=0.34 must render dimmer waveform than 1.0: {px_dim:?} vs {px_full:?}"
    );

    // Default playhead_trail_alpha (0.06) renders dimmer trail than 0.16 (without waveform).
    let render_trail = |alpha: f32| {
        let mut b = Bench::new((240.0, 140.0));
        b.frame(Default::default(), &mut |_| {
            signal_plot(
                "sig",
                test_plot_style(),
                Plot {
                    head: Some(0.5),
                    ..Plot::default()
                }
                .with_playhead_trail_alpha(alpha),
            )
            .h(140.0)
        });
        pixel(&b.render(1.0), 116.0, 80.0)
    };
    let t_low = render_trail(DEFAULT_PLAYHEAD_TRAIL_ALPHA);
    let t_high = render_trail(0.16);
    assert!(
        t_low[2] < t_high[2],
        "trail alpha 0.06 must be dimmer than 0.16: {t_low:?} vs {t_high:?}"
    );
}

#[test]
fn keyframe_filmstrip_hint_select_drag_and_double_click_add() {
    let t = Tokens::default();
    let spec_a = [0.2_f32, 0.8, 0.5, 0.1];
    let spec_b = [0.1_f32, 0.3, 0.9, 0.7];

    // Single keyframe shows the helpful hint.
    let mut b = Bench::new((420.0, 80.0));
    b.frame(Default::default(), &mut |ui| {
        let kfs = [KeyframeThumb {
            position: 0.1,
            spectrum: &spec_a,
        }];
        col([keyframe_filmstrip(ui, &t, "fs", &kfs, 400.0, 0).el])
    });
    assert!((KEYFRAME_FILMSTRIP_H - 44.0).abs() < 1e-6);
    assert!((b.rect("fs").h - KEYFRAME_FILMSTRIP_H).abs() < 0.5);
    assert!(
        b.ui.rect("fs::hint").is_some(),
        "single keyframe shows hint"
    );

    // Empty keyframe slice also keeps the subtle hint visible.
    let mut b_empty = Bench::new((420.0, 60.0));
    b_empty.frame(Default::default(), &mut |ui| {
        col([keyframe_filmstrip(ui, &t, "fs-empty", &[], 400.0, 0).el])
    });
    assert!(
        b_empty.ui.rect("fs-empty::hint").is_some(),
        "empty filmstrip keeps hint visible"
    );

    // Multiple keyframes hide the hint and support select, drag-move, and double-click add.
    let kfs = [
        KeyframeThumb {
            position: 0.1,
            spectrum: &spec_a,
        },
        KeyframeThumb {
            position: 0.65,
            spectrum: &spec_b,
        },
    ];
    let last_action: std::cell::Cell<Option<FilmstripAction>> = std::cell::Cell::new(None);
    let mut b = Bench::new((420.0, 80.0));
    let mut build = |ui: &mut Ui| {
        let out = keyframe_filmstrip(ui, &t, "fs", &kfs, 400.0, 0);
        if out.action.is_some() {
            last_action.set(out.action);
        }
        col([out.el])
    };
    b.frame(Default::default(), &mut build);
    assert!(b.ui.rect("fs::hint").is_none(), "2+ keyframes hide hint");

    // Select card 1 (index 1).
    let card1 = filmstrip_card_rect(420.0, 0.65, 2);
    b.click(centre(card1), &mut build);
    assert_eq!(last_action.get(), Some(FilmstripAction::Select(1)));

    // Drag card 1 horizontally left to ~0.4.
    last_action.set(None);
    let start = centre(card1);
    let end = Vec2::new(170.0, start.y);
    b.hover(start, &mut build);
    b.press(start, &mut build);
    b.move_held(end, false, &mut build);
    match last_action.get() {
        Some(FilmstripAction::Move { index: 1, position }) => {
            assert!(
                (position - 0.4).abs() < 0.05,
                "unexpected dragged position: {position}"
            );
        }
        other => panic!("expected Move for index 1, got {other:?}"),
    }
    b.release(end, &mut build);

    // Double-click empty timeline area (x = 390.0 is well right of card 1).
    last_action.set(None);
    let empty = Vec2::new(390.0, KEYFRAME_FILMSTRIP_H * 0.5);
    b.click(empty, &mut build);
    b.press(empty, &mut build);
    b.release(empty, &mut build);
    match last_action.get() {
        Some(FilmstripAction::AddAt(pos)) => {
            assert!(pos > 0.85, "expected AddAt near right edge, got {pos}");
        }
        other => panic!("expected AddAt, got {other:?}"),
    }
}

#[test]
fn keyframe_filmstrip_warped_matches_plot_view_warp_and_unwarp() {
    let t = Tokens::default();
    let bend = 0.35_f32;
    let strip_w = 420.0_f32;
    let view = PlotView {
        bend,
        time: [0.0, 1.0],
        value: [0.0, 1.0],
        ..PlotView::default()
    };
    let linear_pos = 0.2_f32;
    let warped_rect = filmstrip_card_rect_warped(strip_w, linear_pos, 2, bend);
    let linear_rect = filmstrip_card_rect(strip_w, linear_pos, 2);
    let expected_cx = 10.0 + view.warp(linear_pos) * (strip_w - 20.0);
    assert!(
        (warped_rect.x + warped_rect.w * 0.5 - expected_cx).abs() < 0.01,
        "warped card center must align with PlotView::warp"
    );
    assert!(
        warped_rect.x > linear_rect.x + 20.0,
        "attack-focus bend must expand early keyframe positions rightwards"
    );

    let spec_a = [0.2_f32, 0.8, 0.5, 0.1];
    let spec_b = [0.1_f32, 0.3, 0.9, 0.7];
    let kfs = [
        KeyframeThumb {
            position: linear_pos,
            spectrum: &spec_a,
        },
        KeyframeThumb {
            position: 0.75,
            spectrum: &spec_b,
        },
    ];
    let last_action: std::cell::Cell<Option<FilmstripAction>> = std::cell::Cell::new(None);
    let mut b = Bench::new((strip_w, 60.0));
    let mut build = |ui: &mut Ui| {
        let out = keyframe_filmstrip_warped(ui, &t, "fs-w", &kfs, 400.0, 0, bend);
        if out.action.is_some() {
            last_action.set(out.action);
        }
        col([out.el])
    };
    b.frame(Default::default(), &mut build);

    // Drag card 0 to mid-strip x = 210.0 (warped 0.5) and verify Move position matches unwarp(0.5).
    let start = centre(warped_rect);
    let mid_x = 10.0 + 0.5 * (strip_w - 20.0);
    let end = Vec2::new(mid_x, start.y);
    b.hover(start, &mut build);
    b.press(start, &mut build);
    b.move_held(end, false, &mut build);
    match last_action.get() {
        Some(FilmstripAction::Move { index: 0, position }) => {
            let expected = view.unwarp(0.5);
            assert!(
                (position - expected).abs() < 0.01,
                "expected unwarp(0.5)={expected}, got {position}"
            );
        }
        other => panic!("expected Move for warped card 0, got {other:?}"),
    }
    b.release(end, &mut build);
}

#[test]
fn signal_plot_captures_middle_drag_without_firing_click() {
    let mut b = Bench::new((240.0, 140.0));
    let mut build = |_: &mut Ui| row([signal_plot("plot", test_plot_style(), Plot::default())]);
    b.frame(Default::default(), &mut build);
    let r = b.rect("plot");
    let start = Vec2::new(r.x + r.w * 0.6, r.y + r.h * 0.5);
    let end = Vec2::new(start.x - 40.0, start.y);
    let ptr = |pos, down, pressed, released| {
        PointerInput {
            pos: Some(pos),
            down,
            mods: Mods::default(),
            pressed,
            released,
        }
        .into()
    };

    b.frame(
        ptr(start, Buttons::MIDDLE, Some(Button::Middle), None),
        &mut build,
    );
    assert!(
        b.ui.active_with("plot", Button::Middle),
        "middle-press on signal_plot must capture Button::Middle on its interactive target"
    );

    b.frame(ptr(end, Buttons::MIDDLE, None, None), &mut build);
    assert!(
        b.ui.active_with("plot", Button::Middle),
        "middle-drag must keep Button::Middle capture"
    );

    b.frame(
        ptr(end, Buttons::default(), None, Some(Button::Middle)),
        &mut build,
    );
    assert!(
        !b.ui.active_with("plot", Button::Middle) && !b.ui.clicked_with("plot", Button::Middle),
        "releasing after a middle-drag must release capture without firing a middle-click reset"
    );
}

#[test]
fn signal_plot_fills_bounded_flex_and_preserves_height_in_scroll_containers() {
    let style = test_plot_style();

    // 1. Bounded vertical flex container: fills remaining vertical space between fixed header/footer.
    let mut b_col = Bench::new((640.0, 400.0));
    b_col.frame(Default::default(), &mut |_| {
        col([
            block(morf::prelude::Len::Fill, 40.0).fixed(),
            signal_plot("col-plot", style.clone(), Plot::default()),
            block(morf::prelude::Len::Fill, 40.0).fixed(),
        ])
        .full()
    });
    let r_col = b_col.rect("col-plot");
    assert!(
        (r_col.w - 640.0).abs() < 0.5 && (r_col.h - 320.0).abs() < 0.5,
        "signal_plot must fill remaining space in a bounded flex col: got {r_col:?}"
    );

    // 2. Bounded horizontal flex container: fills remaining width and full height.
    let mut b_row = Bench::new((640.0, 320.0));
    b_row.frame(Default::default(), &mut |_| {
        row([
            signal_plot("row-plot", style.clone(), Plot::default()),
            block(100.0, 200.0).fixed(),
        ])
        .full()
    });
    let r_row = b_row.rect("row-plot");
    assert!(
        (r_row.w - 540.0).abs() < 0.5 && (r_row.h - 320.0).abs() < 0.5,
        "signal_plot must fill remaining width in a bounded flex row: got {r_row:?}"
    );

    // 3. Vertical scroll container (unbounded height): bare signal_plot must NOT collapse to 0.0.
    let mut b_scroll = Bench::new((640.0, 320.0));
    b_scroll.frame(Default::default(), &mut |_| {
        col([
            block(morf::prelude::Len::Fill, 40.0).fixed(),
            signal_plot("scroll-plot", style.clone(), Plot::default()),
        ])
        .full()
        .scroll_y()
    });
    let r_scroll = b_scroll.rect("scroll-plot");
    assert!(
        r_scroll.w > 600.0 && (r_scroll.h - DEFAULT_MIN_HEIGHT).abs() < 0.5,
        "bare signal_plot inside vertical scroll container must keep default non-zero height ({DEFAULT_MIN_HEIGHT}): got {r_scroll:?}"
    );

    // 4. Vertical scroll container with explicit `.h(...)` must honor the requested height.
    let mut b_scroll_h = Bench::new((640.0, 320.0));
    b_scroll_h.frame(Default::default(), &mut |_| {
        col([
            block(morf::prelude::Len::Fill, 40.0).fixed(),
            signal_plot("scroll-h-plot", style.clone(), Plot::default()).h(180.0),
        ])
        .full()
        .scroll_y()
    });
    let r_scroll_h = b_scroll_h.rect("scroll-h-plot");
    assert!(
        (r_scroll_h.h - 180.0).abs() < 0.5,
        "explicit .h(180.0) on signal_plot inside scroll container must be respected: got {r_scroll_h:?}"
    );

    // 5. Vertical scroll container with explicit `.min_h(...)` must honor the requested min-height.
    let mut b_scroll_min = Bench::new((640.0, 320.0));
    b_scroll_min.frame(Default::default(), &mut |_| {
        col([
            block(morf::prelude::Len::Fill, 40.0).fixed(),
            signal_plot("scroll-min-plot", style.clone(), Plot::default()).min_h(160.0),
        ])
        .full()
        .scroll_y()
    });
    let r_scroll_min = b_scroll_min.rect("scroll-min-plot");
    assert!(
        (r_scroll_min.h - 160.0).abs() < 0.5,
        "explicit .min_h(160.0) on signal_plot inside scroll container must be respected: got {r_scroll_min:?}"
    );

    // 6. Explicit `.h(...)` inside a bounded flex col is respected rather than stretched by flex.
    let mut b_fixed_col = Bench::new((640.0, 400.0));
    b_fixed_col.frame(Default::default(), &mut |_| {
        col([
            block(morf::prelude::Len::Fill, 40.0).fixed(),
            signal_plot("fixed-col-plot", style.clone(), Plot::default()).h(160.0),
            block(morf::prelude::Len::Fill, 40.0).fixed(),
        ])
        .full()
    });
    let r_fixed_col = b_fixed_col.rect("fixed-col-plot");
    assert!(
        (r_fixed_col.h - 160.0).abs() < 0.5,
        "explicit .h(160.0) in bounded col must be respected: got {r_fixed_col:?}"
    );
}

#[test]
fn signal_plot_keys_stay_stable_when_idle_and_playhead_only_updates_comet() {
    let style = test_plot_style();
    let mk = |head: Option<f32>, bend: f32, slope: f32| Plot {
        view: PlotView {
            bend,
            ..PlotView::default()
        },
        points: vec![[0.0, 0.2], [0.5, 0.7], [1.0, 0.4]],
        evaluate: Box::new(move |t| (0.2 + slope * t).clamp(0.0, 1.0)),
        x_ticks: vec![(0.0, "0".into()), (1.0, "1s".into())],
        y_ticks: vec![(0.5, "0 dB".into())],
        head,
        ..Plot::default()
    };

    let p1 = mk(Some(0.25), 0.0, 0.5);
    let p2 = mk(Some(0.25), 0.0, 0.5);
    let p_moved_head = mk(Some(0.75), 0.0, 0.5);
    let p_changed_curve = mk(Some(0.25), 0.0, 0.8);
    let p_changed_view = mk(Some(0.25), 0.3, 0.5);

    let k1 = signal_plot_trace_key(&style, &p1, false);
    let k2 = signal_plot_trace_key(&style, &p2, false);
    assert_eq!(k1, k2, "identical plots must yield identical trace keys");

    // Moving the playhead MUST NOT invalidate the trace canvas key.
    assert_eq!(
        k1,
        signal_plot_trace_key(&style, &p_moved_head, false),
        "playhead movement must not invalidate trace canvas key"
    );

    // Changing the evaluate curve shape or view MUST invalidate the trace key.
    assert_ne!(
        k1,
        signal_plot_trace_key(&style, &p_changed_curve, false),
        "changing evaluate curve must invalidate trace key"
    );
    assert_ne!(
        k1,
        signal_plot_trace_key(&style, &p_changed_view, false),
        "changing PlotView must invalidate trace key"
    );

    // Comet key quantizes at 1/4096 of viewport span and changes when playhead or accent moves.
    let c1 = signal_plot_comet_key(&style, p1.view, 0.25, 0.4, DEFAULT_PLAYHEAD_TRAIL_ALPHA);
    let c1_tiny = signal_plot_comet_key(
        &style,
        p1.view,
        0.25 + 1e-5,
        0.4,
        DEFAULT_PLAYHEAD_TRAIL_ALPHA,
    );
    let c2 = signal_plot_comet_key(&style, p1.view, 0.75, 0.4, DEFAULT_PLAYHEAD_TRAIL_ALPHA);
    assert_eq!(c1, c1_tiny, "sub-quantum jitter must share comet cache key");
    assert_ne!(c1, c2, "moving playhead must update comet cache key");

    let mut alt_style = style.clone();
    alt_style.accent = Color::from_rgba8(240, 120, 40, 255);
    assert_ne!(
        c1,
        signal_plot_comet_key(&alt_style, p1.view, 0.25, 0.4, DEFAULT_PLAYHEAD_TRAIL_ALPHA),
        "changing accent color must update comet cache key"
    );

    // Warm vs fresh Ui oracle: cached draws match fresh draws across playhead & state edits.
    let size = morf::prelude::Size::new(360.0, 180.0);
    let mut warm = Ui::default();
    for (step, (head, slope)) in [
        (Some(0.2), 0.5),
        (Some(0.6), 0.5),
        (Some(0.6), 0.8),
        (None, 0.5),
    ]
    .into_iter()
    .enumerate()
    {
        let el = signal_plot("sig", style.clone(), mk(head, 0.0, slope));
        warm.frame(el.clone(), Some(size), Default::default(), 1.0 / 60.0)
            .expect("warm frame");
        let mut fresh = Ui::default();
        fresh
            .frame(el, Some(size), Default::default(), 1.0 / 60.0)
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", warm.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "step {step}: warm keyed signal_plot diverged from fresh Ui"
        );
    }
}

#[test]
fn signal_plot_comet_and_trace_keys_handle_warped_and_zoomed_views() {
    let style = test_plot_style();

    // P0 regression: under strong log-time bend (0.75) and 20x viewport zoom ([0.4, 0.45]),
    // small playhead advances that are visible in screen px must NOT freeze to the same comet key.
    let view = PlotView {
        bend: 0.75,
        value_bend: 0.0,
        time: [0.4, 0.45],
        value: [0.0, 1.0],
    };
    let t_a = view.unwarp(0.41);
    let t_b = view.unwarp(0.412); // ~4% of visible viewport width (~25 px on a 640 px plot), tiny in linear t
    assert!(
        (t_b - t_a).abs() < 1.0 / 512.0,
        "regression precondition: step is smaller than 1/512 in unwarped linear t ({t_a} -> {t_b})"
    );
    let ka = signal_plot_comet_key(&style, view, t_a, 0.5, DEFAULT_PLAYHEAD_TRAIL_ALPHA);
    let kb = signal_plot_comet_key(&style, view, t_b, 0.5, DEFAULT_PLAYHEAD_TRAIL_ALPHA);
    assert_ne!(
        ka, kb,
        "warped + 20x zoomed playhead movement must produce distinct comet keys"
    );

    // P1 regression: warped probing in signal_plot_trace_key catches early-attack curvature edits
    // under bend = 0.75 even when knot coordinates are identical.
    let bend_view = PlotView {
        bend: 0.75,
        ..PlotView::default()
    };
    let mk_bend = |attack_bump: f32| Plot {
        view: bend_view,
        points: vec![[0.0, 1.0], [1.0, 0.0]],
        evaluate: Box::new(move |t| {
            let base = 1.0 - t;
            // Localized bump strictly inside early attack (t < 0.05) where linear 0.25 probing misses.
            if t > 0.0005 && t < 0.05 {
                (base - attack_bump).clamp(0.0, 1.0)
            } else {
                base
            }
        }),
        ..Plot::default()
    };
    let kt_a = signal_plot_trace_key(&style, &mk_bend(0.0), false);
    let kt_b = signal_plot_trace_key(&style, &mk_bend(0.35), false);
    assert_ne!(
        kt_a, kt_b,
        "warped trace probing must detect early-attack curve changes under bend=0.75"
    );
}

/// A stroke under a path clip is finished by one quad over its whole bounds, and every pixel of that quad walks the
/// whole outline. On a software GPU that took DRAMA's editor a minute per window, so the wave must not need it.
#[test]
fn the_wave_needs_no_clip_to_its_outline() {
    fn clips(draws: &[Draw]) -> usize {
        draws
            .iter()
            .map(|draw| match draw {
                Draw::ClipPath { .. } => 1,
                Draw::Clip { ops, .. } | Draw::ClipRounded { ops, .. } => clips(ops),
                _ => 0,
            })
            .sum()
    }
    let samples: Arc<Vec<f32>> = Arc::new(
        (0..4096)
            .map(|i| (i as f32 * 0.05).sin() * (-(i as f32) / 1500.0).exp())
            .collect(),
    );
    let mut bench = Bench::new((400.0, 200.0));
    bench.frame(Default::default(), &mut |_| {
        signal_plot(
            "sig",
            test_plot_style(),
            Plot {
                signal: Some(PlotSignal::Wave {
                    samples: samples.clone(),
                    side: None,
                    duration: 1.0,
                    reference: None,
                }),
                ..Plot::default()
            },
        )
        .h(200.0)
    });
    let count: usize = bench
        .ui
        .scene()
        .commands
        .iter()
        .map(|command| match command {
            PaintCmd::Draw(draw) => clips(std::slice::from_ref(draw)),
            PaintCmd::Draws { draws, .. } => clips(draws),
            _ => 0,
        })
        .sum();
    assert_eq!(count, 0);
}

#[test]
fn signal_plot_hover_hud_marks_do_not_invalidate_trace_key() {
    let style = test_plot_style();
    let mk = |marks: PlotMarks| Plot {
        points: vec![[0.0, 0.2], [0.5, 0.7], [1.0, 0.4]],
        evaluate: Box::new(|t| (0.2 + 0.5 * t).clamp(0.0, 1.0)),
        x_ticks: vec![(0.0, "0".into()), (1.0, "1s".into())],
        y_ticks: vec![(0.5, "0 dB".into())],
        marks,
        ..Plot::default()
    };

    let base = mk(PlotMarks::default());
    let hovered = mk(PlotMarks {
        hot_segment: Some(Point::new(140.0, 90.0)),
        marquee: Some((Point::new(40.0, 40.0), Point::new(180.0, 120.0))),
        readout_at: Some((Point::new(140.0, 90.0), "42.0 ms · -3.0 dB".into())),
        label: Some((1, "50%".into())),
        ..PlotMarks::default()
    });
    let moved = mk(PlotMarks {
        hot_segment: Some(Point::new(220.0, 75.0)),
        readout_at: Some((Point::new(220.0, 75.0), "78.0 ms · -1.0 dB".into())),
        ..PlotMarks::default()
    });

    let k_base = signal_plot_trace_key(&style, &base, false);
    assert_eq!(
        k_base,
        signal_plot_trace_key(&style, &hovered, false),
        "HUD marks (hot_segment, marquee, readout_at, label) must not invalidate trace key"
    );
    assert_eq!(
        k_base,
        signal_plot_trace_key(&style, &moved, false),
        "moving pointer HUD readout/segment must keep trace key identical"
    );

    let h1 = signal_plot_hud_key(
        &style,
        hovered.view,
        hovered.marks.hot_segment,
        hovered.marks.marquee,
        hovered.marks.readout_at.as_ref(),
        None,
    );
    let h2 = signal_plot_hud_key(
        &style,
        moved.view,
        moved.marks.hot_segment,
        moved.marks.marquee,
        moved.marks.readout_at.as_ref(),
        None,
    );
    assert_ne!(
        h1, h2,
        "moving HUD overlays must advance the HUD canvas key"
    );

    // Warm vs fresh Ui oracle across HUD hover transitions (None -> hot_segment+readout -> label -> None).
    let size = morf::prelude::Size::new(360.0, 180.0);
    let mut warm = Ui::default();
    for (step, marks) in [
        PlotMarks::default(),
        PlotMarks {
            hot_segment: Some(Point::new(140.0, 90.0)),
            readout_at: Some((Point::new(140.0, 90.0), "42.0 ms".into())),
            ..PlotMarks::default()
        },
        PlotMarks {
            marquee: Some((Point::new(40.0, 40.0), Point::new(160.0, 110.0))),
            label: Some((1, "knot 1".into())),
            ..PlotMarks::default()
        },
        PlotMarks::default(),
    ]
    .into_iter()
    .enumerate()
    {
        let el = signal_plot("sig", style.clone(), mk(marks));
        warm.frame(el.clone(), Some(size), Default::default(), 1.0 / 60.0)
            .expect("warm frame");
        let mut fresh = Ui::default();
        fresh
            .frame(el, Some(size), Default::default(), 1.0 / 60.0)
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", warm.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "step {step}: warm HUD signal_plot diverged from fresh Ui"
        );
    }
}

#[test]
fn signal_plot_renders_narrow_bump_between_coarse_samples_and_supports_explicit_revision() {
    use morf::prelude::Size;
    use morf_kit_data::signal_plot::{signal_plot_cached, signal_plot_trace_key_with_revision};

    let style = test_plot_style();
    let base_points = vec![[0.0, 0.5], [1.0, 0.5]];

    // A narrow bump strictly inside (0.501, 0.509) sits strictly between 16/32 (0.500) and
    // 17/32 (0.53125), so any 32-interval coarse probe would miss it. Without an explicit
    // curve_revision, opaque `Plot::evaluate` closures must bypass stale trace caching and
    // render the bump on a warm Ui at 1000 px width.
    let flat = Plot {
        points: base_points.clone(),
        evaluate: Box::new(|_| 0.5),
        ..Plot::default()
    };
    let narrow_bump = Plot {
        points: base_points.clone(),
        evaluate: Box::new(|t| {
            if t > 0.501 && t < 0.509 {
                0.5 + 0.4 * ((t - 0.501) / 0.008 * std::f32::consts::PI).sin()
            } else {
                0.5
            }
        }),
        ..Plot::default()
    };

    let size = Size::new(1000.0, 200.0);
    let mut ui = Ui::default();
    ui.frame(
        signal_plot("narrow", style.clone(), flat),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("flat frame");
    let flat_cmds = format!("{:?}", ui.scene().commands);

    ui.frame(
        signal_plot("narrow", style.clone(), narrow_bump),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("bump frame");
    let bump_cmds = format!("{:?}", ui.scene().commands);
    assert_ne!(
        flat_cmds, bump_cmds,
        "narrow bump in 0.501..0.509 at 1000 px must not reuse stale cached trace geometry"
    );

    // Explicit caller curve_revision via `signal_plot_cached` / `signal_plot_trace_key_with_revision`
    // invalidates deterministically without breaking exhaustive `Plot { .. }` struct literals.
    let p_a = Plot {
        points: base_points.clone(),
        evaluate: Box::new(|_| 0.5),
        ..Plot::default()
    };
    let p_b = Plot {
        points: base_points.clone(),
        evaluate: Box::new(|_| 0.5),
        ..Plot::default()
    };
    struct EvalA;
    struct EvalB;
    assert_ne!(
        signal_plot_trace_key_with_revision(
            "narrow_cached",
            std::any::TypeId::of::<EvalA>(),
            &style,
            &p_a,
            false,
            1
        ),
        signal_plot_trace_key_with_revision(
            "narrow_cached",
            std::any::TypeId::of::<EvalA>(),
            &style,
            &p_b,
            false,
            2
        ),
        "advancing explicit curve_revision must invalidate signal_plot_trace_key_with_revision"
    );
    assert_ne!(
        signal_plot_trace_key_with_revision(
            "plot_a",
            std::any::TypeId::of::<EvalA>(),
            &style,
            &p_a,
            false,
            1
        ),
        signal_plot_trace_key_with_revision(
            "plot_b",
            std::any::TypeId::of::<EvalA>(),
            &style,
            &p_b,
            false,
            1
        ),
        "distinct plot element IDs with identical revision must never collide"
    );
    assert_ne!(
        signal_plot_trace_key_with_revision(
            "same_slot",
            std::any::TypeId::of::<EvalA>(),
            &style,
            &p_a,
            false,
            1
        ),
        signal_plot_trace_key_with_revision(
            "same_slot",
            std::any::TypeId::of::<EvalB>(),
            &style,
            &p_b,
            false,
            1
        ),
        "distinct evaluator types with identical ID and revision must never collide"
    );

    // End-to-end 2-independent-plot cache isolation on a warm Ui: two plots sharing the exact
    // same revision (1) and identical knots/style but different evaluators must render distinct
    // scene geometry without colliding in KEYED_FNS.
    let mut ui2 = Ui::default();
    let plot_flat = Plot {
        points: base_points.clone(),
        evaluate: Box::new(|_| 0.25),
        ..Plot::default()
    };
    let plot_ramp = Plot {
        points: base_points,
        evaluate: Box::new(|t| 0.25 + 0.5 * t),
        ..Plot::default()
    };
    ui2.frame(
        signal_plot_cached("plot_left", style.clone(), plot_flat, 1),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("plot_left frame");
    let left_cmds = format!("{:?}", ui2.scene().commands);
    ui2.frame(
        signal_plot_cached("plot_right", style, plot_ramp, 1),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("plot_right frame");
    let right_cmds = format!("{:?}", ui2.scene().commands);
    assert_ne!(
        left_cmds, right_cmds,
        "two independent cached plots with the same revision must render their own curves without colliding"
    );
}

#[test]
fn signal_plot_ghost_curves_with_nan_bounds_do_not_panic() {
    use morf::prelude::Size;

    let style = test_plot_style();
    let mut ui = Ui::default();
    let size = Size::new(400.0, 160.0);

    // 1. Non-finite PlotView value bounds [NaN, NaN] with valid ghost curve.
    let p_nan_view = Plot {
        view: PlotView {
            value: [f32::NAN, f32::NAN],
            ..PlotView::default()
        },
        ghost_curves: vec![vec![[0.0, 0.2], [0.5, 0.8], [1.0, 0.4]]],
        ..Plot::default()
    };
    ui.frame(
        signal_plot("ghost_nan_view", style.clone(), p_nan_view),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("nan view bounds frame");

    // 2. Valid PlotView with NaN ghost segment coordinates.
    let p_nan_pts = Plot {
        ghost_curves: vec![vec![[0.0, 0.2], [f32::NAN, f32::NAN], [1.0, 0.8]]],
        ..Plot::default()
    };
    ui.frame(
        signal_plot("ghost_nan_pts", style, p_nan_pts),
        Some(size),
        Default::default(),
        1.0 / 60.0,
    )
    .expect("nan ghost coords frame");
}

#[test]
fn closest_on_curve_guards_non_finite_inputs_without_panicking() {
    let frame = PlotFrame::new(Rect::new(0.0, 0.0, 400.0, 120.0), PlotView::default());
    let bad_knots = [[f32::NAN, 0.5], [1.0, 0.5]];
    assert!(
        frame
            .closest_on_curve(&bad_knots, |_| 0.5, Point::new(100.0, 60.0), 12.0)
            .is_none(),
        "NaN knot x must return None without panicking"
    );
    let ok_knots = [[0.0, 0.5], [1.0, 0.5]];
    assert!(
        frame
            .closest_on_curve(&ok_knots, |_| f32::NAN, Point::new(100.0, 60.0), 12.0)
            .is_none(),
        "NaN evaluator must return None without panicking"
    );
    assert!(
        frame
            .closest_on_curve(&ok_knots, |_| 0.5, Point::new(f32::NAN, 60.0), 12.0)
            .is_none(),
        "NaN cursor must return None without panicking"
    );
    assert!(
        frame
            .closest_on_curve(&ok_knots, |_| 0.5, Point::new(100.0, 60.0), f32::NAN)
            .is_none(),
        "NaN radius must return None without panicking"
    );
}
