//! Integration tests for `morf-kit` primitives, `Polarity`, `ModSpan`, and the 3 studio families.

use morf::prelude::{block, col, stack, text};
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit::{
    Family, ModSpan, Polarity, Ranged, Shape, Tokens, Tone, Value, art, at, named, swatch,
};

#[test]
fn named_sets_id_role_and_focus_and_at_places_by_fraction() {
    let el = named(text("Gain"), "gain", "Output gain", "slider");
    let a11y = el.a11y.clone().expect("a11y");
    assert_eq!(
        (
            el.id.as_deref(),
            a11y.name.as_str(),
            a11y.role.as_str(),
            el.focusable
        ),
        (Some("gain"), "Output gain", "slider", true)
    );
    for t in [0.0_f32, 0.25, 1.0] {
        let mut ui = morf::Ui::default();
        let root = stack([at(t, block(10.0, 4.0).id("mark"))])
            .w(40.0)
            .h(104.0)
            .id("track");
        ui.begin_frame(
            Default::default(),
            morf::Size::new(200.0, 200.0),
            1.0 / 60.0,
        );
        let _ = ui.end_frame(root);
        let (track, mark) = (
            ui.rect("track").expect("track"),
            ui.rect("mark").expect("mark"),
        );
        let pos = (mark.y - track.y) / (track.h - mark.h);
        assert!(
            (pos - t).abs() < 0.01,
            "placed {t} of the way down, got {pos}"
        );
    }
}

#[test]
fn fill_covers_the_band_and_leaves_the_hole() {
    let t = Tokens::default();
    let outer = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let inner = vec![(0.25, 0.25), (0.25, 0.75), (0.75, 0.75), (0.75, 0.25)];
    let side = t.size.knob * 2.0;
    let mut b = Bench::new((side * 2.0, side * 2.0));
    let mut build = |_: &mut morf::Ui| {
        col([art(
            &t,
            vec![Shape::Fill {
                contours: vec![outer.clone(), inner.clone()],
                ink: Tone::Danger.into(),
                alpha: 1.0,
            }],
            (1.0, 1.0),
            (side, side),
            false,
        )
        .id("ring")])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("ring");
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let at_p =
            |fx: f32, fy: f32| pixel(&px, (r.x + r.w * fx) * scale, (r.y + r.h * fy) * scale);
        let near = |a: [u8; 4], w: [u8; 4]| a.iter().zip(w).all(|(g, w)| g.abs_diff(w) <= 2);
        let outside = pixel(&px, (r.x + r.w * 1.5) * scale, (r.y + r.h * 0.5) * scale);
        let danger = t.color.danger.to_srgb_rgba8();
        for (fx, fy) in [(0.12, 0.5), (0.5, 0.12), (0.88, 0.5), (0.5, 0.88)] {
            let got = at_p(fx, fy);
            assert!(near(got, danger), "{scale}x band at ({fx}, {fy}): {got:?}");
        }
        let hole = at_p(0.5, 0.5);
        assert!(
            near(hole, outside),
            "{scale}x hole {hole:?} vs outside {outside:?}"
        );
        assert!(!near(hole, danger), "{scale}x the hole is not filled");
    }
}

#[test]
fn swatch_shows_its_colour_at_control_size() {
    let t = Tokens::default();
    let picked = t.color.danger.mix(t.color.success, 0.3);
    let mut b = Bench::new((t.size.knob * 2.0, t.size.knob * 2.0));
    let mut build = |_: &mut morf::Ui| col([swatch(&t, picked).id("sw")]).pad(t.space.m);
    b.frame(Default::default(), &mut build);
    let r = b.rect("sw");
    assert!((r.w - t.size.control).abs() < 0.01 && (r.h - t.size.control).abs() < 0.01);
    for scale in [1.0, 2.0] {
        let c = centre(r);
        let got = pixel(&b.render(scale), c.x * scale, c.y * scale);
        let want = picked.to_srgb_rgba8();
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2),
            "{scale}x {got:?} vs {want:?}"
        );
    }
}

/// Exhaustive algebraic & symmetry laws for `Polarity::span`, `ModSpan::span`, and `Ranged::bipolar`.
#[test]
fn polarity_and_mod_span_algebraic_laws() {
    assert_eq!(Polarity::Unipolar.origin(), 0.0);
    assert_eq!(Polarity::Bipolar.origin(), 0.5);

    for i in -20..=120 {
        let x = i as f32 / 100.0;
        let clamped = x.clamp(0.0, 1.0);

        let (ulo, uhi) = Polarity::Unipolar.span(x);
        assert_eq!(ulo, 0.0);
        assert!((uhi - clamped).abs() < 1e-6);
        assert!(!Polarity::Unipolar.is_negative(x));

        let (blo, bhi) = Polarity::Bipolar.span(x);
        assert!(blo <= bhi);
        assert!(blo >= 0.0 && bhi <= 1.0);
        assert!(blo <= 0.5 && bhi >= 0.5, "bipolar span always anchors 0.5");
        assert!(((bhi - blo) - (clamped - 0.5).abs()).abs() < 1e-6);
        assert_eq!(Polarity::Bipolar.is_negative(clamped), clamped < 0.5);

        // Reflection symmetry around 0.5: span(1 - c) is the mirror of span(c).
        let (mlo, mhi) = Polarity::Bipolar.span(1.0 - clamped);
        assert!((blo - (1.0 - mhi)).abs() < 1e-6);
        assert!((bhi - (1.0 - mlo)).abs() < 1e-6);
    }

    // ModSpan clamping and emptiness.
    assert_eq!(ModSpan::new(0.0).span(0.5), None);
    assert_eq!(ModSpan::new(0.25).span(0.9), Some((0.9, 1.0)));
    assert_eq!(ModSpan::new(-0.4).span(0.2), Some((0.0, 0.2)));
    assert_eq!(ModSpan::new(-0.3).span(0.0), None);
    assert_eq!(ModSpan::new(0.3).span(1.0), None);

    // Ranged auto-detects bipolar when range crosses zero, with explicit override.
    let mut pan = 0.0_f32;
    assert!(Value::bipolar(&Ranged::new("pan", &mut pan, -1.0..=1.0)));
    assert!(!Value::bipolar(
        &Ranged::new("pan", &mut pan, -1.0..=1.0).bipolar(false)
    ));
    let mut gain = 0.5_f32;
    assert!(!Value::bipolar(&Ranged::new("gain", &mut gain, 0.0..=1.0)));
    assert!(Value::bipolar(
        &Ranged::new("gain", &mut gain, 0.0..=1.0).bipolar(true)
    ));

    // 3 studio families have distinct identities and chrome invariants.
    let (st, gr, ob) = (Tokens::studio(), Tokens::graphite(), Tokens::obsidian());
    assert_eq!(
        (st.family(), gr.family(), ob.family()),
        (Family::Studio, Family::Graphite, Family::Obsidian)
    );
    assert!(st.radius.control > 0.0 && st.radius.panel > 0.0);
    assert_eq!(
        (
            gr.radius.control,
            gr.radius.panel,
            gr.chrome.gradient_accent
        ),
        (0.0, 0.0, false)
    );
    assert_eq!(
        (
            ob.radius.control,
            ob.radius.panel,
            ob.chrome.gradient_accent
        ),
        (0.0, 0.0, true)
    );
}
