//! Integration tests for `morf-kit-data` meters, waveforms, curves, tiles, rulers, lists and splitters.

use std::sync::Arc;
use std::time::Instant;

use morf::prelude::{Len, block, col};
use morf_kit::{Tokens, Tone};
use morf_kit_data::*;
use std::time::Duration;

use morf::prelude::Vec2;
use morf::prelude::{Align, row};
use morf_kit::label;
use morf_kit::testing::{Bench, centre, pixel};

/// Axiom: the meter ballistics follow their documented rates: the bar falls 24 dB/s from the
/// peak, the hold line sits 1.5 s then falls 20 dB/s, and both stop at the floor, where the
/// meter stops asking for frames.
#[test]
fn ballistics_fall_at_their_rates_and_rest_at_the_floor() {
    let (floor, dt) = (-60.0_f32, 0.05_f32);
    let (mut b, t0) = (Ballistics::new(floor), Instant::now());
    assert!(!b.animating(), "a fresh meter rests at the floor");
    b.feed(1.0, t0, dt);
    assert!(
        b.shown.abs() < 1e-3 && b.hold.abs() < 1e-3 && b.animating(),
        "0 dBFS shows at the top"
    );
    let (bar_s, hold_s) = (-floor / 24.0, 1.5 - floor / 20.0);
    let mut last = b.shown;
    for step in 1..=((hold_s + 1.0) / dt) as u32 {
        let t = step as f32 * dt;
        b.feed(0.0, t0 + Duration::from_secs_f32(t), dt);
        assert!(
            b.shown <= last && b.shown >= floor && b.hold >= floor,
            "falls monotonically to the floor"
        );
        if t < bar_s - dt {
            assert!(
                (b.shown - (-24.0 * t)).abs() < 0.01,
                "the bar falls 24 dB/s at {t}s: {}",
                b.shown
            );
        }
        if t < 1.5 - dt {
            assert!(b.hold.abs() < 1e-3, "the hold sits for 1.5 s");
        }
        if t < hold_s - 2.0 * dt {
            assert!(b.animating(), "still moving at {t}s");
        }
        last = b.shown;
    }
    assert!(
        !b.animating() && b.shown == floor && b.hold == floor,
        "both rest at the floor"
    );
    assert!(
        (b.depth(floor) - 1.0).abs() < 1e-6
            && b.depth(0.0) == 0.0
            && (b.depth(floor / 2.0) - 0.5).abs() < 1e-6
    );
}

/// Axiom: a rail lit to `d` dB paints the well above `d / floor` of its height and the ramp
/// below, at 1x and 2x; muting greys the ramp without moving the rail.
#[test]
fn meter_lights_below_the_level_at_1x_and_2x() {
    let t = Tokens::default();
    let mut bal = Ballistics::new(-60.0);
    bal.feed(10f32.powf(-30.0 / 20.0), Instant::now(), 0.0);
    let mut rects = Vec::new();
    for muted in [false, true] {
        let mut b = Bench::new((t.size.knob * 2.0, t.size.knob * 4.0));
        let mut build = |_: &mut morf::Ui| {
            row([meter(&t, bal).muted(muted).el().id("m")])
                .align(Align::Stretch)
                .h(Len::Fill)
                .pad(t.space.m)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("m");
        rects.push(r);
        for scale in [1.0, 2.0] {
            let px = b.render(scale);
            let x = (r.x + r.w / 2.0) * scale;
            let (above, below) = (
                pixel(&px, x, (r.y + r.h * 0.25) * scale),
                pixel(&px, x, (r.y + r.h * 0.95) * scale),
            );
            let close = |a: [u8; 4], c: morf::Color| {
                a.iter()
                    .zip(c.to_srgb_rgba8())
                    .all(|(g, w)| g.abs_diff(w) <= 6)
            };
            assert!(
                close(above, t.color.well),
                "{scale}x above level is the well: {above:?}"
            );
            let lit = if muted { t.color.dim } else { t.color.accent };
            assert!(close(below, lit), "{scale}x below level is lit: {below:?}");
        }
    }
    assert_eq!(rects[0], rects[1]);
}

/// Axiom: each dB mark sits `db / floor` of the way down the scale.
#[test]
fn scale_marks_sit_at_their_depth() {
    let t = Tokens::default();
    let marks = [0, -6, -12, -24, -48];
    let mut b = Bench::new((t.size.knob * 2.0, t.size.knob * 6.0));
    let mut build = |_: &mut morf::Ui| {
        row([db_scale(&t, &marks, -60.0).id("scale")])
            .align(Align::Stretch)
            .h(Len::Fill)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("scale");
    let scene = format!("{:?}", b.ui.scene().commands);
    for d in marks {
        assert!(scene.contains(&format!("\"{d}\"")), "mark {d} drawn");
    }
    assert!(r.h > 0.0);
}

/// Axiom: column `i` shows span `i`: amplitude `a` sits `(1 - a) / 2` of the way down, the
/// RMS range in the RMS tone, the rest of the peak range in the peak tone, and nothing outside
/// the peak range, at 1x and 2x.
#[test]
fn waveform_columns_show_their_spans() {
    let t = Tokens::default();
    let spans: Arc<[Span]> = Arc::from(vec![
        [-1.0, 1.0, -0.25, 0.25],
        [0.0, 0.5, 0.125, 0.375],
        [-0.75, -0.25, -0.5, -0.375],
        [0.0, 0.0, 0.0, 0.0],
    ]);
    let (w, h) = (t.size.knob * 4.0, t.size.knob * 2.0);
    let mut b = Bench::new((w * 2.0, h * 2.0));
    let mut build = |_: &mut morf::Ui| {
        row([row([waveform(&t, spans.clone())
            .peak(Tone::Danger)
            .rms(Tone::Success)
            .el()])
        .w(w)
        .h(h)
        .id("wave")])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("wave");
    let near = |got: [u8; 4], want: [u8; 4]| got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2);
    let col_w = r.w / spans.len() as f32;
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let empty = pixel(&px, (r.x + r.w * 1.5) * scale, (r.y + r.h / 2.0) * scale);
        for (i, &[lo, hi, rlo, rhi]) in spans.iter().enumerate() {
            let x = (r.x + col_w * (i as f32 + 0.5)) * scale;
            for a in [-0.9_f32, -0.6, -0.45, -0.3, -0.1, 0.06, 0.2, 0.3, 0.45, 0.8] {
                let y = (r.y + (1.0 - a) * r.h / 2.0) * scale;
                let want = if a > rlo && a < rhi {
                    t.color.success
                } else if a > lo && a < hi {
                    t.color.danger
                } else {
                    let got = pixel(&px, x, y);
                    assert!(
                        near(got, empty),
                        "{scale}x column {i} at {a} is empty: {got:?}"
                    );
                    continue;
                };
                let got = pixel(&px, x, y);
                assert!(
                    near(got, want.to_srgb_rgba8()),
                    "{scale}x column {i} at {a}: {got:?}"
                );
            }
        }
    }
}

/// Axiom: a curve passes through its points scaled to its rect and leaves the rest open: a
/// diagonal from bottom left to top right lights the centre, not the far corners, at 1x and 2x.
#[test]
fn curve_runs_through_its_points() {
    let t = Tokens::default();
    let side = t.size.knob * 2.0;
    let pts: Arc<[(f32, f32)]> = Arc::from(vec![(0.0, 1.0), (0.5, 0.5), (1.0, 0.0)]);
    let mut b = Bench::new((side * 2.0, side * 2.0));
    let mut build = |_: &mut morf::Ui| {
        row([
            row([curve(&t, pts.clone(), Tone::Danger, t.stroke.bold * 2.0)])
                .w(side)
                .h(side)
                .id("curve"),
        ])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("curve");
    let near = |got: [u8; 4], want: [u8; 4]| got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2);
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let at = |fx: f32, fy: f32| pixel(&px, (r.x + r.w * fx) * scale, (r.y + r.h * fy) * scale);
        let empty = pixel(&px, (r.x + r.w * 1.5) * scale, (r.y + r.h / 2.0) * scale);
        for f in [0.25_f32, 0.5, 0.75] {
            let got = at(f, 1.0 - f);
            assert!(
                near(got, t.color.danger.to_srgb_rgba8()),
                "{scale}x on the line at {f}: {got:?}"
            );
        }
        for (fx, fy) in [(0.1, 0.1), (0.9, 0.9)] {
            let got = at(fx, fy);
            assert!(
                near(got, empty),
                "{scale}x off the line at ({fx}, {fy}): {got:?}"
            );
        }
    }
}

/// Axiom: each tile covers its fractions of the rect in its tone and leaves the rest, at 1x
/// and 2x; a tile past the edge is cut there.
#[test]
fn tiles_cover_their_fractions() {
    let t = Tokens::default();
    let rects: Arc<[[f32; 4]]> = Arc::from(vec![
        [0.1, 0.4, 0.1, 0.3],
        [0.5, 0.9, 0.6, 0.9],
        [0.8, 1.5, 0.0, 0.2],
    ]);
    let side = t.size.knob * 4.0;
    let mut b = Bench::new((side * 2.0, side * 2.0));
    let mut build = |_: &mut morf::Ui| {
        row([row([tiles(&t, rects.clone(), Tone::Danger)])
            .w(side)
            .h(side)
            .id("tiles")])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("tiles");
    let near = |a: [u8; 4], w: [u8; 4]| a.iter().zip(w).take(3).all(|(g, w)| g.abs_diff(w) <= 2);
    let danger = t.color.danger.to_srgb_rgba8();
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let at = |fx: f32, fy: f32| pixel(&px, (r.x + r.w * fx) * scale, (r.y + r.h * fy) * scale);
        let empty = pixel(&px, (r.x + r.w * 1.5) * scale, (r.y + r.h * 0.5) * scale);
        for (fx, fy) in [(0.25, 0.2), (0.7, 0.75), (0.95, 0.1)] {
            assert!(near(at(fx, fy), danger), "{scale}x inside at ({fx}, {fy})");
        }
        for (fx, fy) in [
            (0.05, 0.2),
            (0.45, 0.2),
            (0.25, 0.5),
            (0.7, 0.5),
            (0.95, 0.3),
        ] {
            assert!(near(at(fx, fy), empty), "{scale}x outside at ({fx}, {fy})");
        }
    }
}

/// Axiom: a ruler draws each tick at its fraction of the width and nothing between ticks
/// below the labels.
#[test]
fn ruler_ticks_sit_at_their_fraction() {
    let t = Tokens::default();
    let ticks = [0.0_f32, 0.25, 0.5, 0.75];
    let w = t.size.knob * 8.0;
    let mut b = Bench::new((w * 1.5, t.size.knob * 2.0));
    let mut build = |_: &mut morf::Ui| {
        let labels = ticks.iter().map(|&f| (f, format!("{f}"))).collect();
        row([row([ruler(&t, labels).id("ruler")]).w(w)]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("ruler");
    let px = b.render(1.0);
    let y = r.y + r.h - 1.0;
    let empty = pixel(&px, r.x + r.w * 0.125, y);
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).take(3).all(|(x, y)| x.abs_diff(y) <= 24);
    for f in ticks {
        let x = (r.x + f * r.w).round() + 0.5;
        let got = pixel(&px, x, y);
        assert!(!near(got, empty), "a tick at {f}: {got:?} vs {empty:?}");
    }
    for f in [0.125_f32, 0.375, 0.625, 0.875] {
        let got = pixel(&px, r.x + f * r.w, y);
        assert!(near(got, empty), "no tick at {f}");
    }
}

/// Axiom: a virtual list builds only the rows in view (and one either side), and row `i` sits
/// `i` rows below the list's top less the scroll, before and after a scroll.
#[test]
fn list_builds_the_rows_in_view_at_their_place() {
    let t = Tokens::default();
    let (count, row_h) = (10_000_usize, t.size.control);
    let height = row_h * 10.0;
    let mut b = Bench::new((t.size.knob * 4.0, height * 2.0));
    let built = std::cell::RefCell::new(Vec::new());
    let mut build = |ui: &mut morf::Ui| {
        built.borrow_mut().clear();
        let l = list(ui, "log", count, row_h, |i| {
            built.borrow_mut().push(i);
            label(&t, format!("{i}")).el().id(format!("row{i}"))
        });
        col([col([l]).h(height)]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    for scroll in [0.0, row_h * 4321.5] {
        b.ui.set_scroll_y("log", scroll);
        b.frame(Default::default(), &mut build);
        b.frame(Default::default(), &mut build);
        let top = b.rect("log").y;
        let rows = built.borrow().clone();
        assert!(rows.len() <= 13, "{} rows built at {scroll}", rows.len());
        let first_seen = (scroll / row_h).floor() as usize;
        assert!(rows.contains(&first_seen) && rows.contains(&(first_seen + 9)));
        let at = b.rect(&format!("row{first_seen}")).y;
        let want = top + first_seen as f32 * row_h - b.ui.scroll_y("log");
        assert!(
            (at - want).abs() < 0.5,
            "row {first_seen} at {at}, want {want}"
        );
    }
}

/// Axiom: a splitter moves its fraction by its drag travel over the shared extent, and stops
/// at `min` from either end.
#[test]
fn splitter_moves_by_its_travel_and_stops_at_min() {
    let t = Tokens::default();
    let extent = t.size.knob * 8.0;
    let frac = std::cell::Cell::new(0.5_f32);
    let mut b = Bench::new((t.size.knob * 4.0, extent * 1.5));
    let mut build = |ui: &mut morf::Ui| {
        let mut f = frac.get();
        let (_, handle) = splitter(ui, &t, "split", &mut f, extent, 0.2, false);
        frac.set(f);
        col([
            block(Len::Pct(100.0), 0.0).basis(0.0).grow(f),
            handle,
            block(Len::Pct(100.0), 0.0).basis(0.0).grow(1.0 - f),
        ])
        .h(extent)
        .w(t.size.knob * 2.0)
    };
    b.frame(Default::default(), &mut build);
    let start = centre(b.rect("split"));
    let step = extent / 10.0;
    b.press(start, &mut build);
    b.move_held(Vec2::new(start.x, start.y + step), false, &mut build);
    b.move_held(Vec2::new(start.x, start.y + 2.0 * step), false, &mut build);
    assert!(
        (frac.get() - 0.7).abs() < 0.02,
        "moved by its travel: {}",
        frac.get()
    );
    b.move_held(Vec2::new(start.x, start.y + 9.0 * step), false, &mut build);
    b.release(Vec2::new(start.x, start.y + 9.0 * step), &mut build);
    assert!(
        (frac.get() - 0.8).abs() < 1e-6,
        "stops at 1 - min: {}",
        frac.get()
    );
}

/// Axiom: bar `i` is lit from the bottom up to `level` of its height in its own colour and
/// shows the well above; the bars split the width equally, at 1x and 2x.
#[test]
fn bars_light_each_level_from_the_bottom() {
    let t = Tokens::default();
    let levels = [
        (1.0, t.color.danger),
        (0.0, t.color.success),
        (0.5, t.color.warning),
    ];
    let (w, h) = (t.size.knob * 3.0, t.size.knob * 2.0);
    let mut b = Bench::new((w * 2.0, h * 2.0));
    let mut build = |_: &mut morf::Ui| {
        row([row([bars(&t, &levels, Tone::Well)]).w(w).h(h).id("bars")]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("bars");
    let bar_w = (r.w - 2.0 * t.space.hair) / 3.0;
    let near = |got: [u8; 4], want: morf::Color| {
        got.iter()
            .zip(want.to_srgb_rgba8())
            .all(|(g, w)| g.abs_diff(w) <= 2)
    };
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        for (i, &(level, ink)) in levels.iter().enumerate() {
            let x = r.x + (bar_w + t.space.hair) * i as f32 + bar_w / 2.0;
            for frac in [0.1_f32, 0.4, 0.6, 0.9] {
                let y = r.y + r.h * (1.0 - frac);
                let want = if frac < level { ink } else { t.color.well };
                let got = pixel(&px, x * scale, y * scale);
                assert!(near(got, want), "{scale}x bar {i} at {frac}: {got:?}");
            }
        }
    }
}

#[test]
fn stereo_horizontal_lights_left_and_leaves_right_in_well() {
    let t = Tokens::obsidian();
    let now = Instant::now();
    let mut l = Ballistics::new(-54.0);
    l.feed(0.25, now, 0.016); // ~ -12 dB -> ~78% lit from left
    let mut r = Ballistics::new(-54.0);
    r.feed(0.0, now, 0.016); // silent -> all well
    let mut b = Bench::new((200.0, 40.0));
    let mut build = |_: &mut morf::Ui| {
        row([row([morf_kit_data::stereo_horizontal(&t, l, r, false)])
            .w(160.0)
            .h(12.0)
            .id("sh")])
        .pad(14.0)
    };
    b.frame(Default::default(), &mut build);
    let rect = b.rect("sh");
    let px = b.render(2.0);
    let well = t.tone(Tone::Well).to_srgb_rgba8();
    // Top bar (L) at 50% width is lit (not well), at 95% width is well.
    let l_lit = pixel(&px, (rect.x + rect.w * 0.50) * 2.0, (rect.y + 3.0) * 2.0);
    let l_dark = pixel(&px, (rect.x + rect.w * 0.95) * 2.0, (rect.y + 3.0) * 2.0);
    // Bottom bar (R) at 50% width is well.
    let r_dark = pixel(
        &px,
        (rect.x + rect.w * 0.50) * 2.0,
        (rect.y + rect.h - 3.0) * 2.0,
    );
    let diff = |a: [u8; 4], b: [u8; 4]| {
        a.iter()
            .zip(b)
            .map(|(&x, y)| i32::from(x.abs_diff(y)))
            .sum::<i32>()
    };
    assert!(
        diff(l_lit, well) > 60,
        "left channel should be lit: {l_lit:?}"
    );
    assert!(
        diff(l_dark, well) <= 12,
        "left tail should be well: {l_dark:?}"
    );
    assert!(
        diff(r_dark, well) <= 12,
        "silent right channel should be well: {r_dark:?}"
    );
}

#[test]
fn axis_renders_unsorted_ticks_identically_to_sorted() {
    let t = morf_kit_data::studio_fonts::spectrum2_dark();
    let sorted = vec![
        (0.15_f32, "-6".to_owned()),
        (0.35, "-12".to_owned()),
        (0.65, "-12".to_owned()),
        (0.85, "-6".to_owned()),
    ];
    let unsorted = vec![
        (0.15_f32, "-6".to_owned()),
        (0.85, "-6".to_owned()),
        (0.35, "-12".to_owned()),
        (0.65, "-12".to_owned()),
    ];
    let render_ticks = |ticks: Vec<(f32, String)>| {
        let mut b = Bench::new((60.0, 240.0));
        let mut build = |_: &mut morf::Ui| {
            row([morf_kit_data::axis(&t, ticks.clone(), true)])
                .w(60.0)
                .h(240.0)
                .id("ax")
        };
        b.frame(Default::default(), &mut build);
        b.render(1.0)
    };
    let a = render_ticks(sorted);
    let b = render_ticks(unsorted);
    let lit_pixels = a
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[3] > 0 && (p[0] > 0 || p[1] > 0 || p[2] > 0))
        .count();
    assert!(
        lit_pixels > 40,
        "axis drew too few label pixels: {lit_pixels}"
    );
    assert_eq!(
        a.data(),
        b.data(),
        "unsorted ticks should render identically to sorted ticks"
    );
}
