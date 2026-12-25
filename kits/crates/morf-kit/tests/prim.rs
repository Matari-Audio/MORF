//! Integration tests for `morf-kit` primitives, `Polarity`, `ModSpan`, and the 3 studio families.

use morf::prelude::{block, col, stack, text};
use morf::theme::Look;
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit::{
    Edge, Elevation, Emphasis, Family, MAX_ELEVATION_STEP, MIN_ELEVATION_STEP, ModReach, ModSpan,
    Palette, Plane, Polarity, Ranged, Rhythm, Ring, Role, Separation, Shape, State, Style, Tokens,
    Tone, Value, apply_surface, art, at, concentric, container, contrast_ratio, named,
    resolve_surface, snap, swatch, tokens_from_style, treat,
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

#[test]
fn tone_overlay_elevation_validation_and_spectrum_policies() {
    // All 3 studio families and all 5 Look presets pass perceptual OKLCH elevation validation
    // across Well -> Canvas -> Surface -> Raised -> Overlay.
    for (name, tokens) in [
        ("studio", Tokens::studio()),
        ("graphite", Tokens::graphite()),
        ("obsidian", Tokens::obsidian()),
        ("StudioDark", Tokens::from_look(Look::StudioDark)),
        ("AnalogWarm", Tokens::from_look(Look::AnalogWarm)),
        ("IceLab", Tokens::from_look(Look::IceLab)),
        ("HighContrast", Tokens::from_look(Look::HighContrast)),
        ("PaperLight", Tokens::from_look(Look::PaperLight)),
    ] {
        assert!(
            tokens.color.validate_elevation().is_ok(),
            "{name}: elevation validation failed: {:?}",
            tokens.color.validate_elevation()
        );
        assert_eq!(tokens.tone(Tone::Overlay), tokens.color.overlay());
    }

    // Broken / flat elevation ladder is rejected with exact violating pair.
    let mut flat: Palette = Tokens::studio().color;
    flat.surface = flat.canvas;
    let err = flat
        .validate_elevation()
        .expect_err("flat ladder must fail");
    assert_eq!((err.lower, err.upper), (Tone::Canvas, Tone::Surface));

    // Chrome::hairline() and Tokens::edged() contract across all 3 families + high contrast.
    let ctrl = |tok: &Tokens| {
        resolve_surface(
            tok,
            Role::Control,
            Role::Group,
            Emphasis::Tonal,
            State::NONE,
            0.0,
            0.0,
        )
    };
    for (name, tok, want_hairline) in [
        ("studio", Tokens::studio(), false),
        ("graphite", Tokens::graphite(), true),
        ("obsidian", Tokens::obsidian(), true),
    ] {
        assert_eq!(tok.chrome.hairline(), want_hairline, "{name}: hairline()");
        assert!(!tok.edged(), "{name}: default theme stays tonal");
        assert_eq!(tok.chrome.popup.fill, Tone::Overlay, "{name}: popup fill");
        assert_eq!(
            tok.chrome.popup.border,
            Some(Tone::Hairline),
            "{name}: popup border"
        );
        assert!(
            ctrl(&tok).edge.is_none(),
            "{name}: tonal control is borderless"
        );

        let hc = tok.high_contrast();
        assert!(hc.chrome.hairline() && hc.edged(), "{name} high_contrast");
        assert!(ctrl(&hc).edge.is_some(), "{name} high_contrast draws edge");
    }

    // Rendered surface separation: tonal Studio draws no stroke, while high-contrast draws one.
    let mut hc_tok = Tokens::studio().high_contrast();
    hc_tok.color.hairline = hc_tok.color.danger;
    let (tonal_surf, hc_surf) = (ctrl(&Tokens::studio()), ctrl(&hc_tok));
    let mut b = Bench::new((160.0, 80.0));
    let mut build = |_: &mut morf::Ui| {
        col([
            apply_surface(block(60.0, 20.0).id("tonal"), &tonal_surf),
            apply_surface(block(60.0, 20.0).id("hc"), &hc_surf),
        ])
        .gap(8.0)
        .pad(8.0)
        .fill(hc_tok.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let px = b.render(2.0);
    let edge = |id| {
        let r = b.rect(id);
        pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 0.5) * 2.0)
    };
    let (tonal_edge, hc_edge) = (edge("tonal"), edge("hc"));
    let danger = hc_tok.color.danger.to_srgb_rgba8();
    let near = |a: [u8; 4], w: [u8; 4], tol: u8| a.iter().zip(w).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(
        !near(tonal_edge, danger, 24),
        "tonal surface must not draw hairline border: edge={tonal_edge:?}"
    );
    assert!(
        near(hc_edge, danger, 24),
        "high-contrast surface must draw hairline border: edge={hc_edge:?}, danger={danger:?}"
    );
}

#[test]
fn snap_ranged_polarity_and_mod_spans_handle_nan_inf_and_degenerate_ranges() {
    assert_eq!(snap(f64::NAN, 4), 0.0);
    assert_eq!(snap(f64::NEG_INFINITY, 4), 0.0);
    assert_eq!(snap(f64::INFINITY, 4), 1.0);
    assert_eq!(snap(-2.0, 0), 0.0);
    assert_eq!(snap(2.0, 0), 1.0);
    assert_eq!(snap(0.49, 4), 0.5);
    assert_eq!(snap(snap(0.37, 7), 7), snap(0.37, 7));

    let mut x = f32::NAN;
    let r = Ranged::new("bad", &mut x, 10.0..=10.0).default(999.0);
    assert_eq!(r.norm(), 0.0);
    assert_eq!(r.default_norm(), 0.0);
    assert_eq!(r.to_norm(f32::INFINITY), 0.0);

    let mut y = 5.0;
    let rev = Ranged::new("rev", &mut y, 10.0..=0.0).default(5.0);
    assert_eq!(rev.norm(), 0.0);
    assert_eq!(rev.default_norm(), 0.0);

    let mut z = 50.0;
    let norm_r = Ranged::new("ok", &mut z, 0.0..=100.0).default(250.0);
    assert_eq!(norm_r.default_norm(), 1.0);
    assert_eq!(norm_r.to_norm(f32::NAN), 0.0);
    assert_eq!(norm_r.to_norm(f32::INFINITY), 1.0);
    assert_eq!(norm_r.to_norm(f32::NEG_INFINITY), 0.0);

    assert_eq!(Polarity::Unipolar.span(f32::NAN), (0.0, 0.0));
    assert_eq!(Polarity::Bipolar.span(f32::NAN), (0.5, 0.5));
    assert_eq!(Polarity::Bipolar.span(f32::NEG_INFINITY), (0.0, 0.5));
    assert_eq!(Polarity::Bipolar.span(f32::INFINITY), (0.5, 1.0));
    assert_eq!(ModSpan::new(f32::NAN).span(0.5), None);
    assert_eq!(ModSpan::new(0.2).span(f32::NAN), None);
    assert_eq!(ModReach::new(f32::NAN, 0.8).bounds(), None);
    assert_eq!(ModReach::new(0.8, 0.2).bounds(), Some((0.2, 0.8)));
    assert_eq!(
        ModReach::new(0.0, 1.0)
            .with_live(Some(f32::NAN))
            .live_span(0.5),
        None
    );
}

#[test]
fn unified_design_plane_styles_elevation_contrast_and_focus_ring_apply() {
    for (name, style) in [
        ("STUDIO", Style::STUDIO),
        ("GRAPHITE", Style::GRAPHITE),
        ("OBSIDIAN", Style::OBSIDIAN),
    ] {
        let t = tokens_from_style(&style);
        assert!(
            t.color.validate_elevation().is_ok(),
            "{name}: elevation invalid: {:?}",
            t.color.validate_elevation()
        );
        let text_cr = contrast_ratio(t.tone(Tone::Ink), t.tone(Tone::Canvas));
        assert!(
            text_cr >= 4.5,
            "{name}: ink/canvas contrast {text_cr:.2} < 4.5"
        );
        let accent_cr = contrast_ratio(t.tone(Tone::OnAccent), t.tone(Tone::Accent));
        assert!(
            accent_cr >= 4.5,
            "{name}: on_accent/accent contrast {accent_cr:.2} < 4.5"
        );
        // Edge::Control always achieves WCAG 1.4.11 >= 3:1 over Surface (including Graphite's
        // translucent alpha=0.14 hairline after linear alpha compositing).
        let ctrl_s = resolve_surface(
            &t,
            Role::Control,
            Role::Group,
            Emphasis::Outline,
            State::NONE,
            0.0,
            0.0,
        );
        let (edge_c, _) = ctrl_s.edge.expect("Outline control has Edge::Control");
        let edge_cr = contrast_ratio(edge_c, t.tone(Tone::Surface));
        assert!(
            edge_cr >= 3.0,
            "{name}: Edge::Control contrast {edge_cr:.2} < 3.0"
        );
    }

    // Alpha-composited contrast_ratio accurately detects Graphite's translucent hairline (< 3.0).
    let gr = tokens_from_style(&Style::GRAPHITE);
    assert!(
        contrast_ratio(gr.tone(Tone::Hairline), gr.tone(Tone::Surface)) < 3.0,
        "alpha=0.14 hairline over dark surface must be < 3.0 contrast"
    );

    // Role::Scrim is a dark dimming scrim (NOT white Tone::Ink), and hover easing preserves
    // fractional tween values instead of snapping to 1.0.
    let scrim = resolve_surface(
        &gr,
        Role::Scrim,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    let scrim_c = scrim.fill.expect("scrim fill");
    assert!(
        scrim_c.0.l < 0.05 && (scrim_c.0.a - 0.32).abs() < 1e-3,
        "scrim must be dark dimming overlay, got {scrim_c:?}"
    );
    let s_rest = resolve_surface(
        &gr,
        Role::Control,
        Role::Group,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    let s_mid = resolve_surface(
        &gr,
        Role::Control,
        Role::Group,
        Emphasis::Tonal,
        State::HOVER,
        0.35,
        0.0,
    );
    let s_full = resolve_surface(
        &gr,
        Role::Control,
        Role::Group,
        Emphasis::Tonal,
        State::HOVER,
        1.0,
        0.0,
    );
    let s_dis = resolve_surface(
        &gr,
        Role::Control,
        Role::Group,
        Emphasis::Tonal,
        State::HOVER.with(State::DISABLED),
        1.0,
        1.0,
    );
    assert_ne!(
        s_mid.fill, s_rest.fill,
        "fractional hover must ease away from rest"
    );
    assert_ne!(
        s_mid.fill, s_full.fill,
        "fractional hover must NOT snap to 1.0"
    );
    assert_eq!(
        s_dis.fill, s_rest.fill,
        "disabled must suppress hover/press"
    );

    // Concentric radius & Gestalt Rhythm math are total and strictly ordered.
    assert_eq!(concentric(12.0, 4.0), 8.0);
    assert_eq!(concentric(4.0, 12.0), 2.0, "never square inside round");
    assert_eq!(concentric(0.0, 12.0), 0.0);
    assert_eq!(concentric(f32::NAN, 4.0), 0.0);
    assert_eq!(concentric(12.0, f32::NAN), 12.0);
    let rh = gr.rhythm();
    assert_eq!(rh, Rhythm::from_unit(8.0));
    assert!(0.0 < rh.pair && rh.pair < rh.peer && rh.peer < rh.group && rh.group < rh.section);

    // Gestalt `heading` & `section_with` render borderless proximity hierarchy in real `Ui`.
    let mut bg = Bench::new((240.0, 200.0));
    let mut build_g = |_: &mut morf::Ui| {
        col([
            container::section_with(
                &gr,
                "Routing",
                "Signal path",
                [block(80.0, 20.0).id("p1"), block(80.0, 20.0).id("p2")],
            )
            .id("sec1"),
            container::heading(&gr, "Output", "Master bus").id("hp2"),
        ])
        .pad(8.0)
    };
    bg.frame(Default::default(), &mut build_g);
    let (p1, p2) = (bg.rect("p1"), bg.rect("p2"));
    assert!(
        ((p2.y - (p1.y + p1.h)) - rh.peer).abs() < 0.5,
        "section sibling gap must equal rhythm.peer ({}), got {}",
        rh.peer,
        p2.y - (p1.y + p1.h)
    );
    assert!(
        bg.rect("hp2").y >= bg.rect("sec1").y + bg.rect("sec1").h - 0.5,
        "section must sit cleanly above next section"
    );

    // Policy spot checks: nested Group has no card cage, OPEN alone has no ring, FOCUS_VISIBLE
    // adds an outset ring without changing border edge.
    let nested = treat(
        Role::Group,
        Plane::Panel,
        Emphasis::Tonal,
        State::NONE,
        Separation::Tonal,
    );
    assert_eq!((nested.edge, nested.plane), (Edge::None, Plane::Raised));
    let open_only = treat(
        Role::Control,
        Plane::Panel,
        Emphasis::Outline,
        State::OPEN,
        Separation::Tonal,
    );
    assert_eq!(open_only.ring, Ring::None);
    assert_eq!(open_only.edge, Edge::Control);
    let fv = treat(
        Role::Control,
        Plane::Panel,
        Emphasis::Outline,
        State::OPEN.with(State::FOCUS_VISIBLE),
        Separation::Tonal,
    );
    assert_eq!(fv.ring, Ring::Outset);
    assert_eq!(fv.edge, Edge::Control);
    let modal = treat(
        Role::Modal,
        Plane::Page,
        Emphasis::Tonal,
        State::NONE,
        Separation::Tonal,
    );
    assert!(modal.fill == Tone::Overlay && modal.opaque && modal.lift == Elevation::Floating);

    // Real morf::Ui end-to-end render: plane::apply appends focus ring WITHOUT overwriting
    // pre-existing caller shadows OR `.stroke()` borders!
    let mut t = tokens_from_style(&Style::GRAPHITE);
    t.chrome.focus_ring = Tone::Danger;
    t.color.hairline = t.color.success;
    let s_fv = resolve_surface(
        &t,
        Role::Control,
        Role::Group,
        Emphasis::Outline,
        State::FOCUS_VISIBLE,
        0.0,
        0.0,
    );
    assert!(s_fv.edge.is_some() && s_fv.ring.is_some());
    let mut b = Bench::new((140.0, 100.0));
    let mut build = |_: &mut morf::Ui| {
        // Caller attaches an offset solid drop shadow below (`oy = 12.0`) before `apply_surface`.
        let base = block(60.0, 24.0)
            .shadow(0.0, 12.0, 0.0, 0.0, t.tone(Tone::Warning))
            .id("btn");
        col([apply_surface(base, &s_fv)])
            .pad(20.0)
            .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let px = b.render(2.0);
    let r = b.rect("btn");
    // Transparent Outline surface (`fill == None`) downgrades Ring::Outset to Ring::Inset so
    // `El::shadow` never paints a solid focus-color rectangle behind the content.
    let ring_px = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
    let danger = t.tone(Tone::Danger).to_srgb_rgba8();
    assert!(
        ring_px.iter().zip(danger).all(|(g, w)| g.abs_diff(w) <= 32),
        "transparent Outline focus ring must render inset on perimeter: got {ring_px:?}, want {danger:?}"
    );
    // Sample above the caller's `oy = 12.0` offset drop shadow to verify the inset focus ring
    // leaves the transparent interior clear of focus color.
    let interior_px = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 6.0) * 2.0);
    let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();
    assert!(
        interior_px
            .iter()
            .zip(canvas)
            .all(|(g, w)| g.abs_diff(w) <= 12),
        "transparent Outline interior must stay canvas (no solid focus fill): got {interior_px:?}, want {canvas:?}"
    );
    // Caller's offset shadow at `y = r.y + r.h + 8.0` MUST survive `apply_surface`.
    let caller_sh_px = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + r.h + 8.0) * 2.0);
    let warning = t.tone(Tone::Warning).to_srgb_rgba8();
    assert!(
        caller_sh_px
            .iter()
            .zip(warning)
            .all(|(g, w)| g.abs_diff(w) <= 32),
        "plane::apply must append shadows and preserve caller shadows: got {caller_sh_px:?}, want {warning:?}"
    );
}

#[test]
fn tonal_ladder_invariant_across_all_looks_and_styles() {
    use morf::prelude::Color;
    const LADDER: [Tone; 5] = [
        Tone::Well,
        Tone::Canvas,
        Tone::Surface,
        Tone::Raised,
        Tone::Overlay,
    ];
    const TEXT_GROUNDS: [Tone; 6] = [
        Tone::Well,
        Tone::Canvas,
        Tone::Surface,
        Tone::Raised,
        Tone::Overlay,
        Tone::Field,
    ];

    let display_l = |c: Color| {
        let [r, g, b, _] = c.to_srgb_rgba8();
        Color::from_rgb8(r, g, b).0.l
    };

    for (name, is_dark, tokens) in [
        ("Studio", true, Tokens::studio()),
        ("Graphite", true, Tokens::graphite()),
        ("Obsidian", true, Tokens::obsidian()),
        ("StudioDark", true, Tokens::from_look(Look::StudioDark)),
        ("AnalogWarm", true, Tokens::from_look(Look::AnalogWarm)),
        ("IceLab", true, Tokens::from_look(Look::IceLab)),
        ("HighContrast", true, Tokens::from_look(Look::HighContrast)),
        ("PaperLight", false, Tokens::from_look(Look::PaperLight)),
    ] {
        let toward_ink = if is_dark { 1.0 } else { -1.0 };
        let well = tokens.tone(Tone::Well);
        let well_rgb = well.to_srgb_rgba8();
        if is_dark {
            assert!(
                well.0.l >= 0.17,
                "{name}: dark Well L={:.4} plunged into a near-black hole ({well_rgb:?})",
                well.0.l
            );
            assert!(
                well_rgb[..3].iter().copied().max().unwrap_or(0) >= 18,
                "{name}: dark Well sRGB {well_rgb:?} is too close to #000000"
            );
        } else {
            assert!(
                well.0.l <= 0.99,
                "{name}: light Well L={:.4} clipped to pure white",
                well.0.l
            );
        }

        for pair in LADDER.windows(2) {
            let (lo, hi) = (pair[0], pair[1]);
            let (lo_c, hi_c) = (tokens.tone(lo), tokens.tone(hi));
            let step = (hi_c.0.l - lo_c.0.l) * toward_ink;
            assert!(
                (MIN_ELEVATION_STEP..=MAX_ELEVATION_STEP).contains(&step),
                "{name}: {lo:?} ({:.4}) -> {hi:?} ({:.4}) step ΔL={step:.4} outside [{MIN_ELEVATION_STEP}, {MAX_ELEVATION_STEP}]",
                lo_c.0.l,
                hi_c.0.l
            );
            let shown_step = (display_l(hi_c) - display_l(lo_c)) * toward_ink;
            assert!(
                shown_step >= 0.015,
                "{name}: sRGB-quantized {lo:?} -> {hi:?} ΔL={shown_step:.4} collapsed (< 0.015)"
            );
        }

        assert!(
            tokens.color.validate_elevation().is_ok(),
            "{name}: validate_elevation failed: {:?}",
            tokens.color.validate_elevation()
        );

        let ink = tokens.tone(Tone::Ink);
        let muted = tokens.tone(Tone::Dim);
        for ground_tone in TEXT_GROUNDS {
            let ground = tokens.tone(ground_tone);
            let ink_cr = contrast_ratio(ink, ground);
            let muted_cr = contrast_ratio(muted, ground);
            assert!(
                ink_cr >= 4.5,
                "{name}: Tone::Ink on {ground_tone:?} contrast {ink_cr:.2} < 4.5"
            );
            assert!(
                muted_cr >= 4.5,
                "{name}: Tone::Dim on {ground_tone:?} contrast {muted_cr:.2} < 4.5"
            );
        }
    }

    // Collapsed mush (< 0.025 step) is rejected.
    let mut mush: Palette = Tokens::studio().color;
    let base = mush.canvas.0;
    mush.surface = Color::oklch(base.l + 0.010, base.c, base.h);
    let err = mush
        .validate_elevation()
        .expect_err("mushy ladder must fail");
    assert_eq!((err.lower, err.upper), (Tone::Canvas, Tone::Surface));

    // Reversed ordering is rejected.
    let mut reversed: Palette = Tokens::studio().color;
    std::mem::swap(&mut reversed.surface, &mut reversed.raised);
    assert!(
        reversed.validate_elevation().is_err(),
        "reversed ladder must fail"
    );
}

#[test]
fn plane_field_matches_surface_across_themes_states_and_non_well_parents() {
    let themes = [
        ("studio", Tokens::studio()),
        ("graphite", Tokens::graphite()),
        ("obsidian", Tokens::obsidian()),
        ("dark", Tokens::from_look(Look::StudioDark)),
        ("light", Tokens::from_look(Look::PaperLight)),
        ("high_contrast_look", Tokens::from_look(Look::HighContrast)),
        ("studio_hc", Tokens::studio().high_contrast()),
        (
            "light_hc",
            Tokens::from_look(Look::PaperLight).high_contrast(),
        ),
    ];
    let states = [
        State::NONE,
        State::HOVER,
        State::FOCUS_VISIBLE,
        State::OPEN,
        State::OPEN.with(State::FOCUS_VISIBLE),
        State::SELECTED,
        State::DISABLED,
        State::HOVER.with(State::DISABLED),
    ];
    for (name, t) in &themes {
        for state in states {
            for hover in [0.0_f32, 0.5, 1.0] {
                let got = morf_kit::plane::field(t, state, hover);
                let want = resolve_surface(
                    t,
                    Role::Field,
                    Role::Canvas,
                    Emphasis::Tonal,
                    state,
                    hover,
                    0.0,
                );
                assert_eq!(got, want, "{name} {state:?} hover={hover}");

                // Non-well raised parents resolve identical fill, ink, muted, radius, lift, and ring
                // because `Plane::enter(PlaneRole::Well) == Plane::Well` for every non-well parent.
                for parent in [Role::Group, Role::Control, Role::Floating] {
                    let on_parent =
                        resolve_surface(t, Role::Field, parent, Emphasis::Tonal, state, hover, 0.0);
                    assert_eq!(
                        (
                            got.fill, got.ramp, got.lift, got.radius, got.ink, got.muted, got.ring
                        ),
                        (
                            on_parent.fill,
                            on_parent.ramp,
                            on_parent.lift,
                            on_parent.radius,
                            on_parent.ink,
                            on_parent.muted,
                            on_parent.ring
                        ),
                        "{name} {state:?} hover={hover} parent={parent:?}"
                    );
                    if !t.edged() {
                        assert_eq!(
                            got.edge, on_parent.edge,
                            "{name} tonal edge must match on {parent:?}"
                        );
                    }
                }
            }
        }
    }
}
