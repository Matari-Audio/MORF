//! Integration tests for `ResponsePlotCanvas`, `BipolarMeter`, axis helpers, `PlotCrosshair`,
//! `AxisReadout`, `BandFocusOverlay`, and `ReferenceGuide`.

use morf::prelude::{Color, Id, Input, Len, Size, Ui, Vec2, block, col, row, stack};
use morf::raw::{Draw, PaintCmd};
use morf_kit::testing::{Bench, pixel};
use morf_kit::{Tokens, Tone};
use morf_kit_data::{
    AxisReadout, BandFocusOverlay, BandRailEdge, BipolarMeter, PlotCrosshair, ReadoutAnchor,
    ReferenceGuide, ResponsePlotCanvas, db_axis, db_axis_grid, format_hz, freq_axis,
    freq_axis_grid,
};

#[test]
fn response_plot_canvas_fills_stack_without_zero_width_collapse() {
    let t = Tokens::studio();
    let mut b = Bench::new((480.0, 240.0));
    b.frame(Input::default(), &mut |_| {
        stack([ResponsePlotCanvas::from_tokens(&t)
            .curve(vec![(0.0, 0.5), (0.5, 0.25), (1.0, 0.75)])
            .grid(vec![0.25, 0.5, 0.75], vec![0.25, 0.5, 0.75])
            .zero(0.5)
            .el()
            .id("plot")])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let r = b.rect("plot");
    assert!(
        (r.w - 480.0).abs() < 0.5 && (r.h - 240.0).abs() < 0.5,
        "ResponsePlotCanvas::el() inside stack! must fill parent instead of collapsing to 0 width: {r:?}"
    );
}

#[test]
fn response_plot_canvas_default_fills_stack_and_flex_and_honors_compact_overrides() {
    let t = Tokens::studio();

    // 1. Default (empty dynamic layer) fills a stack without 0-width / 0-height collapse.
    let mut b_empty = Bench::new((480.0, 240.0));
    b_empty.frame(Input::default(), &mut |_| {
        stack([ResponsePlotCanvas::default().el().id("empty-plot")])
            .w(Len::Fill)
            .h(Len::Fill)
    });
    let r_empty = b_empty.rect("empty-plot");
    assert!(
        (r_empty.w - 480.0).abs() < 0.5 && (r_empty.h - 240.0).abs() < 0.5,
        "ResponsePlotCanvas::default().el() inside stack! must fill parent: {r_empty:?}"
    );

    // 2. Bounded flex column and row fill remaining space without collapsing.
    let mut b_col = Bench::new((400.0, 240.0));
    b_col.frame(Input::default(), &mut |_| {
        col([
            block(Len::Fill, 40.0).fixed(),
            ResponsePlotCanvas::default().el().id("col-plot"),
            block(Len::Fill, 40.0).fixed(),
        ])
        .full()
    });
    let r_col = b_col.rect("col-plot");
    assert!(
        (r_col.w - 400.0).abs() < 0.5 && (r_col.h - 160.0).abs() < 0.5,
        "ResponsePlotCanvas in bounded flex col must fill remaining height: {r_col:?}"
    );

    let mut b_row = Bench::new((400.0, 120.0));
    b_row.frame(Input::default(), &mut |_| {
        row([
            block(80.0, Len::Fill).fixed(),
            ResponsePlotCanvas::from_tokens(&t)
                .curve(vec![(0.0, 0.5), (1.0, 0.5)])
                .el()
                .id("row-plot"),
        ])
        .full()
    });
    let r_row = b_row.rect("row-plot");
    assert!(
        (r_row.w - 320.0).abs() < 0.5 && (r_row.h - 120.0).abs() < 0.5,
        "ResponsePlotCanvas in bounded flex row must fill remaining width: {r_row:?}"
    );

    // 3. Explicit compact sparkline overrides (.w / .h) are honored on empty and populated plots.
    let mut b_compact = Bench::new((400.0, 200.0));
    b_compact.frame(Input::default(), &mut |_| {
        col([
            ResponsePlotCanvas::default()
                .el()
                .w(160.0)
                .h(24.0)
                .id("compact-empty"),
            ResponsePlotCanvas::from_tokens(&t)
                .curve(vec![(0.0, 0.8), (0.5, 0.4), (1.0, 0.2)])
                .el()
                .w(180.0)
                .h(24.0)
                .id("compact-populated"),
            stack([ResponsePlotCanvas::from_tokens(&t)
                .curve(vec![(0.0, 0.7), (1.0, 0.3)])
                .el()
                .full()])
            .w(Len::Fill)
            .h(24.0)
            .id("compact-sparkline-wrapper"),
        ])
        .full()
    });
    let r_ce = b_compact.rect("compact-empty");
    let r_cp = b_compact.rect("compact-populated");
    let r_sw = b_compact.rect("compact-sparkline-wrapper");
    assert!(
        (r_ce.w - 160.0).abs() < 0.5 && (r_ce.h - 24.0).abs() < 0.5,
        "compact empty ResponsePlotCanvas must honor .w(160.0).h(24.0): {r_ce:?}"
    );
    assert!(
        (r_cp.w - 180.0).abs() < 0.5 && (r_cp.h - 24.0).abs() < 0.5,
        "compact populated ResponsePlotCanvas must honor .w(180.0).h(24.0): {r_cp:?}"
    );
    assert!(
        (r_sw.w - 400.0).abs() < 0.5 && (r_sw.h - 24.0).abs() < 0.5,
        "compact sparkline stack wrapper must honor .h(24.0): {r_sw:?}"
    );
}

#[test]
fn response_plot_canvas_fill_gradient_and_warm_cache_oracle() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let base = ResponsePlotCanvas::from_tokens(&t)
        .curve(vec![(0.0, 0.2), (0.5, 0.2), (1.0, 0.2)])
        .grid(vec![0.5], vec![0.5])
        .zero(1.0);

    // Without fill_gradient vs with fill_gradient: interior below curve at y=0.5 must brighten.
    let render_mid = |spec: ResponsePlotCanvas| {
        let mut b = Bench::new((200.0, 120.0));
        b.frame(Input::default(), &mut |_| spec.clone().el().id("p"));
        pixel(&b.render(1.0), 100.0, 60.0)
    };
    let bare_px = render_mid(base.clone());
    let filled_px = render_mid(
        base.clone()
            .fill_gradient(accent.with_alpha(0.65), accent.with_alpha(0.15)),
    );
    assert_ne!(
        bare_px, filled_px,
        "fill_gradient must paint visible area fill under curve: bare={bare_px:?} vs filled={filled_px:?}"
    );

    // Warm vs fresh Ui oracle across previously omitted visual fields.
    let alt = Color::from_rgba8(240, 100, 60, 255);
    let steps = vec![
        base.clone(),
        base.clone().grid_colors(alt, alt),
        base.clone().strokes(2.0, 2.0, 3.5, 4.0),
        base.clone()
            .fill_gradient(alt.with_alpha(0.5), alt.with_alpha(0.0)),
        base.clone().curve(vec![(0.0, 0.8), (0.5, 0.3), (1.0, 0.7)]),
        base,
    ];
    let size = Size::new(240.0, 120.0);
    let mut warm = Ui::default();
    for (idx, spec) in steps.into_iter().enumerate() {
        let el = spec.el();
        warm.frame(el.clone(), Some(size), Input::default(), 1.0 / 60.0)
            .expect("warm frame");
        let mut fresh = Ui::default();
        fresh
            .frame(el, Some(size), Input::default(), 1.0 / 60.0)
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", warm.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "step {idx}: keyed ResponsePlotCanvas painted stale draws"
        );
    }
}

#[test]
fn axis_helpers_build_clean_freq_and_db_ticks() {
    assert_eq!(format_hz(20.0), "20");
    assert_eq!(format_hz(100.0), "100");
    assert_eq!(format_hz(1_000.0), "1k");
    assert_eq!(format_hz(2_500.0), "2.5k");
    assert_eq!(format_hz(10_000.0), "10k");
    assert_eq!(format_hz(20_000.0), "20k");
    assert_eq!(format_hz(f64::NAN), "0");

    let f_ticks = freq_axis(20.0, 20_000.0);
    assert!(f_ticks.windows(2).all(|w| w[0].0 < w[1].0));
    let f_labels: Vec<&str> = f_ticks.iter().map(|(_, s)| s.as_str()).collect();
    for expected in ["20", "100", "1k", "10k", "20k"] {
        assert!(
            f_labels.contains(&expected),
            "freq_axis missing {expected:?}; got {f_labels:?}"
        );
    }
    let f_grid = freq_axis_grid(20.0, 20_000.0);
    assert!(!f_grid.is_empty());
    assert!(f_grid.iter().all(|&x| x > 0.0 && x < 1.0));

    let d_ticks = db_axis(12.0, -60.0, 12.0);
    let d_labels: Vec<&str> = d_ticks.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(
        d_labels,
        vec!["+12", "0", "-12", "-24", "-36", "-48", "-60"]
    );
    assert!((d_ticks[0].0 - 0.0).abs() < 1e-5);
    assert!((d_ticks.last().expect("last").0 - 1.0).abs() < 1e-5);
    let d_grid = db_axis_grid(12.0, -60.0, 12.0);
    assert_eq!(d_grid.len(), 5);
    assert!(d_grid.iter().all(|&y| y > 0.0 && y < 1.0));

    // Non-finite or degenerate bounds must return empty instead of fabricated ticks.
    assert!(db_axis(f64::NAN, -60.0, 12.0).is_empty());
    assert!(db_axis(12.0, f64::NEG_INFINITY, 12.0).is_empty());
    assert!(db_axis(-12.0, -12.0, 6.0).is_empty());
    // Valid bounds with invalid step_db still falls back to AxisScale ticks.
    assert!(!db_axis(12.0, -60.0, 0.0).is_empty());
}

#[test]
fn crosshair_and_axis_readout_render_inside_plot_bounds() {
    let t = Tokens::studio();
    let ch_a = PlotCrosshair::from_tokens(&t, (0.25, 0.4));
    let ch_b = PlotCrosshair::from_tokens(&t, (0.75, 0.4));
    assert_ne!(ch_a.key(), ch_b.key());
    assert_ne!(ch_a.key(), ch_a.clone().solid().key());
    assert_ne!(ch_a.key(), ch_a.clone().no_dot().key());

    for anchor in [
        ReadoutAnchor::TopRight,
        ReadoutAnchor::BottomLeft,
        ReadoutAnchor::Cursor {
            pos: (0.85, 0.15),
            size: Vec2::new(320.0, 180.0),
        },
    ] {
        let mut b = Bench::new((320.0, 180.0));
        b.frame(Input::default(), &mut |_| {
            stack([
                ResponsePlotCanvas::from_tokens(&t).el(),
                PlotCrosshair::from_tokens(&t, (0.85, 0.15)).el(),
                AxisReadout::new(&t, "4.2k", "+3.0 dB")
                    .anchor(anchor)
                    .reserve("20.0k · -60.0 dB")
                    .el()
                    .id("readout"),
            ])
            .w(Len::Fill)
            .h(Len::Fill)
        });
        let r = b.rect("readout");
        assert!(
            r.w > 0.0
                && r.h > 0.0
                && r.x >= 0.0
                && r.x + r.w <= 320.5
                && r.y >= 0.0
                && r.y + r.h <= 180.5,
            "AxisReadout ({anchor:?}) must fit inside plot bounds: {r:?}"
        );
    }
}

#[test]
fn band_focus_overlay_rail_is_strictly_outside_plot_preventing_edge_knot_occlusion() {
    let t = Tokens::studio();
    for edge in [BandRailEdge::Top, BandRailEdge::Bottom] {
        let mut b = Bench::new((400.0, 220.0));
        b.frame(Input::default(), &mut |_| {
            let plot = block(Len::Fill, Len::Fill)
                .fill(t.tone(Tone::Well))
                .id("plot");
            BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
                .hot(true, false)
                .rail_edge(edge)
                .tips("Low cut", "High cut")
                .wrap(&t, plot, Id::of("band::lo"), Id::of("band::hi"), 400.0)
        });
        let plot_r = b.rect("plot");
        let lo_r = b.rect("band::lo");
        let hi_r = b.rect("band::hi");
        assert!(
            plot_r.w > 390.0 && plot_r.h > 180.0,
            "plot keeps full area: {plot_r:?}"
        );
        assert!(
            lo_r.w >= 8.0 && lo_r.h >= 12.0,
            "lo handle has usable hit box: {lo_r:?}"
        );
        assert!(
            hi_r.w >= 8.0 && hi_r.h >= 12.0,
            "hi handle has usable hit box: {hi_r:?}"
        );

        // Strict geometric disjointness: neither band handle overlaps the plot's Y range.
        for (name, hr) in [("lo", lo_r), ("hi", hi_r)] {
            let disjoint = hr.y + hr.h <= plot_r.y + 0.01 || hr.y >= plot_r.y + plot_r.h - 0.01;
            assert!(
                disjoint,
                "{edge:?} band handle `{name}` ({hr:?}) must NOT overlap plot ({plot_r:?})"
            );
        }

        // Interior grips must be centered on their boundary hairlines (0.2*400=80, 0.8*400=320).
        let lo_cx = lo_r.x + 0.5 * lo_r.w;
        let hi_cx = hi_r.x + 0.5 * hi_r.w;
        assert!(
            (lo_cx - 80.0).abs() < 0.5 && (hi_cx - 320.0).abs() < 0.5,
            "grips must center on boundary hairlines: lo_cx={lo_cx}, hi_cx={hi_cx}"
        );
    }

    // Narrow band ((hi - lo) * w < grip_w): grips must never invert (lo.x <= hi.x).
    let mut b_narrow = Bench::new((400.0, 220.0));
    b_narrow.frame(Input::default(), &mut |_| {
        let plot = block(Len::Fill, Len::Fill)
            .fill(t.tone(Tone::Well))
            .id("plot");
        BandFocusOverlay::from_tokens(&t, (0.50, 0.505))
            .grip_width(12.0)
            .wrap(&t, plot, Id::of("narrow::lo"), Id::of("narrow::hi"), 400.0)
    });
    let n_lo = b_narrow.rect("narrow::lo");
    let n_hi = b_narrow.rect("narrow::hi");
    assert!(
        n_lo.x <= n_hi.x + 1e-4,
        "narrow band grips must never invert: lo={n_lo:?}, hi={n_hi:?}"
    );
    assert!(
        (n_lo.x + 0.5 * n_lo.w - 200.0).abs() < 0.5 && (n_hi.x + 0.5 * n_hi.w - 202.0).abs() < 0.5,
        "narrow band grips stay centered on their boundaries: lo={n_lo:?}, hi={n_hi:?}"
    );

    // Non-finite inputs must be sanitized cleanly without NaN layout coords.
    let mut b_nan = Bench::new((320.0, 160.0));
    b_nan.frame(Input::default(), &mut |_| {
        stack([
            BandFocusOverlay::from_tokens(&t, (f32::NAN, f32::INFINITY)).wrap(
                &t,
                block(Len::Fill, Len::Fill),
                Id::of("nan::lo"),
                Id::of("nan::hi"),
                f32::NAN,
            ),
            AxisReadout::new(&t, "0", "0")
                .at_cursor((f32::NAN, f32::INFINITY), Vec2::new(f32::NAN, 160.0))
                .el()
                .id("nan::readout"),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let rr = b_nan.rect("nan::readout");
    assert!(
        rr.x.is_finite() && rr.y.is_finite() && rr.w.is_finite() && rr.h.is_finite(),
        "non-finite cursor readout must stay finite: {rr:?}"
    );
}

#[test]
fn band_focus_overlay_renders_resting_inline_grips_and_hot_boundary_rules() {
    let t = Tokens::studio();
    let band = BandFocusOverlay::from_tokens(&t, (0.0, 1.0));

    // Render resting full-band plot with `overlay_visuals` on top of a flat well backdrop.
    let mut b_rest = Bench::new((240.0, 120.0));
    b_rest.frame(Input::default(), &mut |_| {
        stack([
            block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well)),
            band.overlay_visuals(),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let rest_px = b_rest.render(1.0);
    let bg = pixel(&rest_px, 120.0, 60.0);

    // 1. Resting full-band overlay renders both inline edge grips near the top inset (`y in 16..28`).
    assert_ne!(
        pixel(&rest_px, 1.0, 22.0),
        bg,
        "left resting inline grip must paint visibly over the well"
    );
    assert_ne!(
        pixel(&rest_px, 238.0, 22.0),
        bg,
        "right resting inline grip must paint visibly over the well"
    );
    // 2. Full-range rest keeps corner rails and lower interior unobstructed (no resting rules/wedges).
    assert_eq!(
        pixel(&rest_px, 5.0, 2.0),
        bg,
        "resting top-left corner must remain clear without legacy wedge clutter"
    );
    assert_eq!(
        pixel(&rest_px, 234.0, 2.0),
        bg,
        "resting top-right corner must remain clear without legacy wedge clutter"
    );
    assert_eq!(
        pixel(&rest_px, 8.0, 14.0),
        bg,
        "area beside inline grips must remain unobstructed"
    );

    // 3. Hot state brightens the inline grip into `hot_color` and reveals the boundary rule.
    let mut b_hot = Bench::new((240.0, 120.0));
    b_hot.frame(Input::default(), &mut |_| {
        stack([
            block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well)),
            band.clone().hot(true, false).overlay_visuals(),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let hot_px = b_hot.render(1.0);
    assert_ne!(
        pixel(&hot_px, 1.0, 22.0),
        pixel(&rest_px, 1.0, 22.0),
        "hot inline grip must brighten relative to resting grip"
    );
    assert_ne!(
        pixel(&hot_px, 1.0, 60.0),
        bg,
        "hot boundary must reveal the full-span boundary rule"
    );

    // 4. Narrowing dims outside-band curtains over a plot surface and reveals both boundary rules.
    let mut b_narrow = Bench::new((240.0, 120.0));
    b_narrow.frame(Input::default(), &mut |_| {
        stack([
            block(Len::Fill, Len::Fill).fill(t.tone(Tone::Surface)),
            BandFocusOverlay::from_tokens(&t, (0.2, 0.8)).overlay_visuals(),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let narrow_px = b_narrow.render(1.0);
    let surface_bg = pixel(&narrow_px, 120.0, 60.0);
    assert_ne!(
        pixel(&narrow_px, 10.0, 60.0),
        surface_bg,
        "narrowed left outside-band curtain must dim the plot surface"
    );
    assert_ne!(
        pixel(&narrow_px, 230.0, 60.0),
        surface_bg,
        "narrowed right outside-band curtain must dim the plot surface"
    );
    assert_ne!(
        pixel(&narrow_px, 48.0, 60.0),
        surface_bg,
        "narrowed low boundary rule must paint visibly"
    );
    assert_ne!(
        pixel(&narrow_px, 192.0, 60.0),
        surface_bg,
        "narrowed high boundary rule must paint visibly"
    );
}

#[test]
fn bipolar_meter_labels_and_readout_fill_slot() {
    let t = Tokens::studio();
    let mut b = Bench::new((260.0, 24.0));
    b.frame(Input::default(), &mut |_| {
        stack([BipolarMeter::from_tokens(&t, 0.65)
            .held(Some(-0.2))
            .labels("-1", "+1")
            .readout("+0.65")
            .el()
            .id("meter")])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let r = b.rect("meter");
    assert!(
        (r.w - 260.0).abs() < 0.5 && (r.h - 24.0).abs() < 0.5,
        "labeled BipolarMeter must fill its slot: {r:?}"
    );
}

#[test]
fn reference_guide_draws_labeled_horizontal_and_vertical_lines_inside_bounds() {
    let t = Tokens::studio();
    let h = ReferenceGuide::horizontal(&t, 0.5).label("0 dB");
    let v = ReferenceGuide::vertical(&t, 0.75).label("Note Off").solid();
    assert_ne!(
        h.key(),
        ReferenceGuide::horizontal(&t, 0.5).label("-6 dB").key()
    );
    assert_ne!(
        v.key(),
        ReferenceGuide::vertical(&t, 0.75).label("Note Off").key()
    );

    let mut b = Bench::new((320.0, 160.0));
    b.frame(Input::default(), &mut |_| {
        stack([
            ResponsePlotCanvas::from_tokens(&t).el(),
            h.clone().el(),
            v.clone().el(),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let mut texts = Vec::new();
    for cmd in &b.ui.scene().commands {
        match cmd {
            PaintCmd::Draw(Draw::Text(dt)) => texts.push(dt.text.clone()),
            PaintCmd::Draws { draws, .. } => {
                for d in draws.iter() {
                    if let Draw::Text(dt) = d {
                        texts.push(dt.text.clone());
                    }
                }
            }
            _ => {}
        }
    }
    assert!(
        texts.contains(&"0 dB".to_string()),
        "missing horizontal guide label: {texts:?}"
    );
    assert!(
        texts.contains(&"Note Off".to_string()),
        "missing vertical guide label: {texts:?}"
    );
}
