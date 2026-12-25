//! K10–K13 headless: music glyphs placed by SMuFL origin (oracle: the face's own glyph box), art in a
//! `w × h` view (oracle: the even fit `min(w / vw, h / vh)`), and palette inks that are not one role
//! (oracle: ΔEok between the colours the display shows, and the colour each ink names).

mod common;

use common::{HEAD, NOTEHEAD, UPM, music_tokens, staff};
use morf::prelude::{Color, Look, col};
use morf::theme::ThemeSpec;
use morf_kit::testing::{Bench, pixel};
use morf_kit::{Face, Ink, Palette, SERIES, SERIES_GAP, Shape, Tokens, Tone, art, delta_e};

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
}

/// Axiom: a notehead's ink fills exactly its SMuFL box placed at its origin, whatever the staff
/// position and the scale; a head half above the art is cut at the art's top edge.
#[test]
fn a_glyph_fills_its_smufl_box_at_its_origin() {
    let t = music_tokens();
    assert!(
        t.fonts.get(Face::Music).is_some(),
        "the music face is a normal face"
    );
    let space = t.size.knob / 4.0;
    let (view, top) = ((24.0, 8.0), 2.0);
    // On the middle line, in a space, on a ledger position below the staff, and two spaces above the
    // top line, where it straddles the art's top edge.
    let heads = [(2.0, 4.0), (6.0, 3.0), (10.0, 10.0), (14.0, -4.0)];
    let ink = Ink::Tone(Tone::Accent);
    let mut b = Bench::new((
        view.0 * space + 2.0 * t.space.m,
        view.1 * space + 2.0 * t.space.m,
    ));
    let mut build = |_: &mut morf::Ui| {
        col([art(
            &t,
            staff(view.0, top, &heads, ink),
            view,
            (view.0 * space, view.1 * space),
            false,
        )
        .id("art")])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("art");
    let em = 4.0 * space;
    let [x0, y0, x1, y1] = HEAD.map(|v| f32::from(v) * em / f32::from(UPM));
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let at = |x: f32, y: f32| pixel(&px, x * scale, y * scale);
        let want = t.ink(ink).to_srgb_rgba8();
        let bg = at(r.x - t.space.m * 0.5, r.y - t.space.m * 0.5);
        // A row clear of every staff line by 1.5 px, so only a head can ink it.
        let clear = |y: f32| {
            let f = (y - r.y) / space - top;
            f < -0.2 || f > 4.2 || (f - f.round()).abs() * space > 1.5
        };
        for &(hx, pos) in &heads[..3] {
            let (ox, oy) = (r.x + hx * space, r.y + (top + pos * 0.5) * space);
            let (l, rr, tp, bt) = (ox + x0, ox + x1, oy - y1, oy - y0);
            assert!(
                near(at((l + rr) / 2.0, oy), want, 2),
                "{scale}x head {pos}: ink at the box centre"
            );
            // Along the origin row the head spans its whole box: ink just inside each side, none just outside.
            assert!(
                near(at(l + 1.5, oy), want, 2),
                "{scale}x head {pos}: ink reaches the left edge"
            );
            assert!(
                near(at(rr - 1.5, oy), want, 2),
                "{scale}x head {pos}: ink reaches the right edge"
            );
            for x in [l - 1.5, rr + 1.5] {
                assert!(
                    !near(at(x, oy), want, 40),
                    "{scale}x head {pos}: no ink beside the box at x {x}"
                );
            }
            for y in [tp - 1.5, bt + 1.5] {
                if clear(y) {
                    assert!(
                        !near(at((l + rr) / 2.0, y), want, 40),
                        "{scale}x head {pos}: no ink past the box at y {y}"
                    );
                }
            }
        }
        let (hx, pos) = heads[3];
        let (cx, oy) = (r.x + hx * space + x1 / 2.0, r.y + (top + pos * 0.5) * space);
        assert!(
            oy - y1 < r.y && oy - y0 > r.y,
            "test premise: the last head straddles the art's top edge"
        );
        assert!(
            near(at(cx, r.y + 1.0), want, 2),
            "{scale}x: the straddling head shows inside the art"
        );
        assert!(
            near(at(cx, r.y - 1.0), bg, 2),
            "{scale}x: and is clipped above it"
        );
    }
}

/// Without a music face a glyph draws nothing (and nothing fails).
#[test]
fn a_glyph_without_a_music_face_draws_nothing() {
    let t = Tokens::default();
    let space = t.size.knob / 4.0;
    let shapes = vec![Shape::Glyph {
        ch: NOTEHEAD,
        at: (1.0, 3.0),
        em: 4.0,
        ink: Tone::Accent.into(),
    }];
    let mut b = Bench::new((8.0 * space, 8.0 * space));
    let mut build = |_: &mut morf::Ui| {
        col([art(
            &t,
            shapes.clone(),
            (4.0, 4.0),
            (4.0 * space, 4.0 * space),
            false,
        )
        .id("art")])
        .pad(space)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("art");
    let px = b.render(1.0);
    assert!(near(
        pixel(&px, r.x + 1.3 * space, r.y + 3.0 * space),
        pixel(&px, 1.0, 1.0),
        2
    ));
}

/// Axiom (K12): a `vw × vh` view fits its `w × h` box evenly, by `min(w / vw, h / vh)`, from the top-left
/// corner: a fill over the whole view covers exactly that much of the box, wide or tall.
#[test]
fn art_fits_a_wide_view_evenly_from_its_corner() {
    let t = Tokens::default();
    let u = t.size.control;
    let view = (12.0, 2.0);
    let whole = vec![Shape::Fill {
        contours: vec![vec![
            (0.0, 0.0),
            (view.0, 0.0),
            (view.0, view.1),
            (0.0, view.1),
        ]],
        ink: Tone::Danger.into(),
        alpha: 1.0,
    }];
    for size in [(12.0 * u, 4.0 * u), (6.0 * u, 4.0 * u)] {
        let k = (size.0 / view.0).min(size.1 / view.1);
        let mut b = Bench::new((size.0 + 2.0 * u, size.1 + 2.0 * u));
        let mut build =
            |_: &mut morf::Ui| col([art(&t, whole.clone(), view, size, false).id("art")]).pad(u);
        b.frame(Default::default(), &mut build);
        let r = b.rect("art");
        assert!(
            (r.w - size.0).abs() < 0.01 && (r.h - size.1).abs() < 0.01,
            "the art takes its box: {r:?} vs {size:?}"
        );
        let (fw, fh) = (view.0 * k, view.1 * k);
        let danger = t.tone(Tone::Danger).to_srgb_rgba8();
        for scale in [1.0, 2.0] {
            let px = b.render(scale);
            let at = |x: f32, y: f32| pixel(&px, (r.x + x) * scale, (r.y + y) * scale);
            for (x, y, inside) in [
                (1.0, 1.0, true),
                (fw - 1.0, fh - 1.0, true),
                (fw - 1.0, fh + 1.5, false),
                (fw + 1.5, 1.0, false),
            ] {
                if x >= size.0 || y >= size.1 {
                    continue;
                }
                assert_eq!(
                    near(at(x, y), danger, 2),
                    inside,
                    "{scale}x {size:?}: ({x}, {y}) inside the fitted view is {inside}"
                );
            }
        }
    }
}

/// Axiom (K13): the series colours stay ≥ [`SERIES_GAP`] ΔEok apart from each other in every look, repeat
/// after [`SERIES`], and paint exactly the colour they name; a ramp between two roles starts and
/// ends on them; `apart` reports a pair that sits too close.
#[test]
fn series_inks_stay_apart_and_paint_what_they_name() {
    for look in [
        Look::StudioDark,
        Look::AnalogWarm,
        Look::IceLab,
        Look::HighContrast,
        Look::PaperLight,
    ] {
        let t = Tokens::from_look(look);
        let series: Vec<Ink> = (0..SERIES).map(Ink::Series).collect();
        let mut worst = f32::MAX;
        for (i, &a) in series.iter().enumerate() {
            for &b in &series[i + 1..] {
                worst = worst.min(delta_e(t.ink(a), t.ink(b)));
            }
            assert_eq!(
                t.ink(a),
                t.ink(Ink::Series(i as u8 + SERIES)),
                "{look:?}: the series repeats"
            );
        }
        eprintln!("{look:?}: closest series pair {worst:.3} ΔEok");
        assert!(
            worst >= SERIES_GAP,
            "{look:?}: two series colours sit {worst} ΔEok apart"
        );
        assert_eq!(t.color.apart(&series, SERIES_GAP), Ok(()), "{look:?}");
        assert!(
            t.color
                .apart(&series, worst + 1e-4)
                .is_err_and(|(_, _, d)| (d - worst).abs() < 1e-5),
            "{look:?}: apart names the closest pair"
        );
        let same = [
            Ink::Tone(Tone::Ink),
            Ink::Between(Tone::Ink, Tone::Accent, 0.0),
        ];
        assert!(
            t.color.apart(&same, 0.01).is_err_and(|(_, _, d)| d < 1e-3),
            "{look:?}: a ramp starts on its first role"
        );
        assert!(
            delta_e(
                t.ink(Ink::Between(Tone::Ink, Tone::Accent, 1.0)),
                t.tone(Tone::Accent)
            ) < 1e-3,
            "{look:?}: and ends on its second"
        );
    }
    let t = Tokens::default();
    let u = t.size.control;
    for k in [0, 5, 11] {
        let fill = vec![Shape::Fill {
            contours: vec![vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]],
            ink: Ink::Series(k),
            alpha: 1.0,
        }];
        let mut b = Bench::new((3.0 * u, 3.0 * u));
        let mut build = |_: &mut morf::Ui| {
            col([art(&t, fill.clone(), (1.0, 1.0), (u, u), false).id("art")]).pad(u)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("art");
        for scale in [1.0, 2.0] {
            let got = pixel(
                &b.render(scale),
                (r.x + r.w / 2.0) * scale,
                (r.y + r.h / 2.0) * scale,
            );
            assert!(
                near(got, t.ink(Ink::Series(k)).to_srgb_rgba8(), 2),
                "{scale}x series {k}: {got:?}"
            );
        }
    }
}

fn display_lightness(c: Color) -> f32 {
    Color::from_linear_rgba(c.to_linear_rgba()).0.l
}

/// Every categorical series ink stays clearly readable against the canvas (`ΔEok >= 0.25` and
/// `|ΔL| >= 0.22` on dark grounds, `ΔEok >= 0.20` on light grounds) while keeping all 16 series
/// colours `>= SERIES_GAP` apart across every built-in look, family preset, and low-glare
/// dark-graphite theme.
#[test]
fn series_inks_keep_canvas_contrast_floor_across_looks_and_dark_graphite() {
    let low_glare_spec = ThemeSpec {
        contrast: 0.9,
        ..ThemeSpec::new(
            Color::oklch(0.175, 0.0, 0.0),
            Color::oklch(0.68, 0.014, 150.0),
        )
    };
    let low_glare = Palette::from_spec(&low_glare_spec);
    let mut low_glare_dim_ink = low_glare;
    low_glare_dim_ink.ink = Color::oklch(0.72, 0.0, 0.0);

    let dark_palettes: Vec<(&str, Palette)> = vec![
        ("StudioDark", Palette::from_look(Look::StudioDark)),
        ("AnalogWarm", Palette::from_look(Look::AnalogWarm)),
        ("IceLab", Palette::from_look(Look::IceLab)),
        ("HighContrast", Palette::from_look(Look::HighContrast)),
        ("Studio", Tokens::studio().color),
        ("Graphite", Tokens::graphite().color),
        ("Obsidian", Tokens::obsidian().color),
        ("LowGlareGraphite", low_glare),
        ("LowGlareGraphiteDimInk", low_glare_dim_ink),
    ];

    let light_palettes: Vec<(&str, Palette)> = vec![
        ("PaperLight", Palette::from_look(Look::PaperLight)),
        (
            "LightWarm",
            Palette::from_spec(&ThemeSpec::new(
                Color::oklch(0.94, 0.01, 70.0),
                Color::oklch(0.45, 0.14, 45.0),
            )),
        ),
    ];

    let all_series: Vec<Ink> = (0..SERIES).map(Ink::Series).collect();
    for (name, palette) in &dark_palettes {
        assert_eq!(
            palette.apart(&all_series, SERIES_GAP),
            Ok(()),
            "{name}: all 16 series colours must stay >= {SERIES_GAP} ΔEok apart"
        );
        let canvas_l = display_lightness(palette.canvas);
        for k in 0..SERIES {
            let c = palette.series(k);
            let de = delta_e(c, palette.canvas);
            let dl = (display_lightness(c) - canvas_l).abs();
            assert!(
                de >= 0.25,
                "{name} series({k}): ΔEok vs canvas {de:.4} < 0.25 (series L={:.3}, canvas L={canvas_l:.3})",
                display_lightness(c)
            );
            assert!(
                dl >= 0.22,
                "{name} series({k}): |ΔL| vs canvas {dl:.4} < 0.22 (series L={:.3}, canvas L={canvas_l:.3})",
                display_lightness(c)
            );
        }
    }

    for (name, palette) in &light_palettes {
        assert_eq!(
            palette.apart(&all_series, SERIES_GAP),
            Ok(()),
            "{name}: all 16 series colours must stay >= {SERIES_GAP} ΔEok apart"
        );
        for k in 0..SERIES {
            let c = palette.series(k);
            let de = delta_e(c, palette.canvas);
            assert!(
                de >= 0.20,
                "{name} series({k}): ΔEok vs canvas {de:.4} < 0.20 (series L={:.3}, canvas L={:.3})",
                display_lightness(c),
                display_lightness(palette.canvas)
            );
        }
    }

    // Sweep accent hues around the colour wheel on dark-graphite grounds so no hue rotation can
    // violate SERIES_GAP or drop below the dark-ground canvas contrast floor.
    for (name, base) in [
        ("LowGlareGraphite", low_glare),
        ("LowGlareGraphiteDimInk", low_glare_dim_ink),
    ] {
        let canvas_l = display_lightness(base.canvas);
        for deg in (0..360).step_by(15) {
            let mut p = base;
            p.accent = Color::oklch(p.accent.0.l, p.accent.0.c, deg as f32);
            assert_eq!(
                p.apart(&all_series, SERIES_GAP),
                Ok(()),
                "{name}@{deg}deg: series pair fell below {SERIES_GAP}"
            );
            for k in 0..SERIES {
                let c = p.series(k);
                assert!(
                    delta_e(c, p.canvas) >= 0.25 && (display_lightness(c) - canvas_l).abs() >= 0.22,
                    "{name}@{deg}deg series({k}): canvas contrast floor violated"
                );
            }
        }
    }

    // Degenerate zero-span and non-finite inputs must remain finite and panic-free.
    let mut flat = Palette::from_look(Look::StudioDark);
    flat.ink = flat.canvas;
    let mut non_finite = Palette::from_look(Look::StudioDark);
    non_finite.canvas = Color::oklch(f32::NAN, 0.0, 0.0);
    non_finite.ink = Color::oklch(f32::INFINITY, 0.0, 0.0);
    non_finite.accent = Color::oklch(0.7, 0.15, f32::NEG_INFINITY);
    for palette in [flat, non_finite] {
        for k in 0..SERIES {
            let c = palette.series(k);
            assert!(
                c.0.l.is_finite()
                    && (0.0..=1.0).contains(&c.0.l)
                    && c.0.c.is_finite()
                    && c.0.h.is_finite(),
                "degenerate series({k}) produced non-finite colour: {c:?}"
            );
        }
    }
}
