//! The knob and slider canvases are keyed (`canvas_keyed`): a warm `Ui` reuses last frames' draws. Oracle: the
//! same element tree painted by a fresh `Ui`, whose cache is empty, so it draws every canvas afresh. Each frame
//! changes one input the drawing reads (value, style, theme, hover, keyboard focus) or repeats an earlier state,
//! and the two must paint the same commands.

use morf::prelude::{
    El, Input, IntoEl, Key, KeyPress, Len, Mods, PointerInput, Size, Ui, col, row,
};
use morf_kit::testing::{Bench, Recorder, centre};
use morf_kit::{Tokens, Tone};
use morf_kit_controls::{
    KnobStyle, Pointer, SliderStyle, ToggleStyle, Variant, button, drag_value, fader_meter, knob,
    pan_wedges, segmented, slider, toggle, vslider, wedge,
};

/// Styles that each differ from the one before them in one field.
fn knob_styles() -> Vec<KnobStyle> {
    let (graphite, studio, obsidian) = (
        KnobStyle::graphite(),
        KnobStyle::studio(),
        KnobStyle::obsidian(),
    );
    let pointer = Pointer {
        from: 0.18,
        to: 0.52,
        width: 0.075,
        dot: 0.0,
        tone: Some(Tone::Ink),
    };
    vec![
        graphite,
        KnobStyle {
            ring: 0.8,
            ..graphite
        },
        KnobStyle {
            width: 0.2,
            ..graphite
        },
        KnobStyle {
            hover_width: 0.28,
            ..graphite
        },
        KnobStyle {
            inset: 0.1,
            ..graphite
        },
        KnobStyle {
            round: true,
            ..graphite
        },
        KnobStyle {
            face: None,
            ..graphite
        },
        KnobStyle {
            track: Tone::Well,
            ..graphite
        },
        studio,
        obsidian,
        KnobStyle {
            pointer: Some(Pointer {
                from: 0.3,
                ..pointer
            }),
            ..studio
        },
        KnobStyle {
            pointer: Some(Pointer { to: 0.6, ..pointer }),
            ..studio
        },
        KnobStyle {
            pointer: Some(Pointer {
                width: 0.2,
                ..pointer
            }),
            ..studio
        },
        KnobStyle {
            pointer: Some(Pointer {
                dot: 0.1,
                ..pointer
            }),
            ..studio
        },
        KnobStyle {
            pointer: Some(Pointer {
                tone: None,
                ..pointer
            }),
            ..studio
        },
        KnobStyle {
            pointer: None,
            ..studio
        },
    ]
}

fn slider_styles() -> Vec<SliderStyle> {
    let studio = SliderStyle::studio();
    vec![
        studio,
        SliderStyle {
            rail: studio.rail * 2.0,
            ..studio
        },
        SliderStyle {
            thumb: None,
            ..studio
        },
        SliderStyle {
            track: Tone::Field,
            ..studio
        },
        SliderStyle::graphite(),
        SliderStyle::obsidian(),
    ]
}

/// The default tokens, then copies that each change one thing a control reads.
fn themes() -> Vec<Tokens> {
    let base = Tokens::default();
    let edit = |f: fn(&mut Tokens)| {
        let mut t = base.clone();
        f(&mut t);
        t
    };
    let other = Tokens::from_look(morf::theme::Look::PaperLight).color;
    vec![
        base.clone(),
        edit(|t| t.color.field = Tokens::from_look(morf::theme::Look::PaperLight).color.field),
        edit(|t| {
            t.color.raised = Tokens::from_look(morf::theme::Look::PaperLight)
                .color
                .raised
        }),
        edit(|t| t.color.ink = Tokens::from_look(morf::theme::Look::PaperLight).color.ink),
        edit(|t| {
            t.color.accent = Tokens::from_look(morf::theme::Look::PaperLight)
                .color
                .accent
        }),
        edit(|t| t.stroke.hairline = 2.0),
        Tokens {
            color: other,
            ..base
        },
    ]
}

/// What a frame changes: indices into the themes and styles, the two values, and where the pointer is.
#[derive(Clone, Copy, PartialEq)]
enum Pointing {
    Away,
    Knob,
    Slider,
}
#[derive(Clone, Copy)]
struct State {
    theme: usize,
    knob: f64,
    slider: f64,
    knob_style: usize,
    slider_style: usize,
    pointer: Pointing,
    tab: bool,
    vertical: bool,
}

#[test]
fn keyed_controls_paint_what_a_fresh_ui_paints() {
    let (themes, knobs, sliders) = (themes(), knob_styles(), slider_styles());
    let size = (themes[0].size.knob * 8.0, themes[0].size.knob * 4.0);
    let s0 = State {
        theme: 0,
        knob: 0.3,
        slider: 0.6,
        knob_style: 0,
        slider_style: 0,
        pointer: Pointing::Away,
        tab: false,
        vertical: false,
    };
    let studio_idx = knobs
        .iter()
        .position(|k| *k == KnobStyle::studio())
        .expect("studio listed");
    let mut steps = vec![
        s0,
        s0,
        State { knob: 0.7, ..s0 },
        State { knob: 0.3, ..s0 },
        State { slider: 0.1, ..s0 },
        s0,
    ];
    // The first slot turns vertical at the same size: the rail's axis is all that changed. Before any hover, so no
    // easing colour changes the key with it.
    steps.extend([
        State {
            vertical: true,
            ..s0
        },
        State {
            vertical: true,
            ..s0
        },
        s0,
    ]);
    steps.extend(
        (0..themes.len())
            .chain([0])
            .map(|theme| State { theme, ..s0 }),
    );
    // The pointer's ink is the theme's, so themes again on a style with a pointer.
    steps.extend((0..themes.len()).chain([0]).map(|theme| State {
        theme,
        knob_style: studio_idx,
        ..s0
    }));
    steps.extend(
        (0..knobs.len())
            .chain([0])
            .map(|knob_style| State { knob_style, ..s0 }),
    );
    steps.extend(
        (0..sliders.len())
            .chain([0])
            .map(|slider_style| State { slider_style, ..s0 }),
    );
    // Hover mixes the arc toward ink, so it shows on the accent-arc style; and on the slider's accent fill.
    steps.extend(
        [
            Pointing::Knob,
            Pointing::Knob,
            Pointing::Knob,
            Pointing::Away,
            Pointing::Away,
        ]
        .map(|pointer| State {
            pointer,
            knob_style: studio_idx,
            ..s0
        }),
    );
    steps.extend(
        [
            Pointing::Slider,
            Pointing::Slider,
            Pointing::Slider,
            Pointing::Away,
            Pointing::Away,
        ]
        .map(|pointer| State { pointer, ..s0 }),
    );
    // Keyboard focus rings the knob in a hairline; it stays while the pointer stays away, so the hairline
    // width changes under it.
    let hair = themes
        .iter()
        .position(|t| t.stroke.hairline != themes[0].stroke.hairline)
        .expect("a hairline theme");
    steps.extend([
        State { tab: true, ..s0 },
        s0,
        State { theme: hair, ..s0 },
        s0,
    ]);
    let (mut kv, mut sv, mut vv) = (
        Recorder::new("k", s0.knob),
        Recorder::new("s", s0.slider),
        Recorder::new("v", 0.5),
    );
    let mut b = Bench::new(size);
    let mut at = None;
    for (f, st) in steps.iter().enumerate() {
        (kv.norm, sv.norm) = (st.knob, st.slider);
        let t = &themes[st.theme];
        let mut tree = None;
        let mut build = |ui: &mut Ui| -> El {
            let el = row([
                knob(ui, t, &mut kv).style(knobs[st.knob_style]).el(),
                if st.vertical {
                    vslider(ui, t, &mut sv)
                } else {
                    slider(ui, t, &mut sv)
                }
                .style(sliders[st.slider_style])
                .el()
                .size(t.size.knob * 2.0, t.size.knob * 2.0),
                vslider(ui, t, &mut vv).el().h(t.size.knob * 2.0),
            ])
            .gap(t.space.m)
            .pad(t.space.m)
            .into_el();
            tree = Some(el.clone());
            el
        };
        let point = match (st.pointer, at) {
            (Pointing::Knob, Some((k, _))) => Some(k),
            (Pointing::Slider, Some((_, s))) => Some(s),
            _ => None,
        };
        let input: Input = match point {
            Some(p) => PointerInput {
                pos: Some(p),
                ..PointerInput::default()
            }
            .into(),
            _ if st.tab => Input {
                keys: vec![KeyPress {
                    key: Key::Tab,
                    mods: Mods::default(),
                }],
                ..Input::default()
            },
            _ => Input::default(),
        };
        b.frame(input, &mut build);
        at = Some((centre(b.rect("k")), centre(b.rect("s"))));
        let mut fresh = Ui::default();
        fresh
            .frame(
                tree.expect("built"),
                Some(Size::new(size.0, size.1)),
                Input::default(),
                1.0 / 60.0,
            )
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", b.ui.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "frame {f}: a keyed control painted stale draws"
        );
    }
}

/// Differential oracle: runs two identical `Bench` instances fed the exact same inputs — `memo` with
/// memoization active (`accessibility == false`) and `oracle` with memoization bypassed (`accessibility == true`,
/// which never affects layout or paint commands). Across steady frames and value, hover, focus, style, label,
/// outer-modifier, and theme transitions, both must produce identical paint commands and hit rects.
#[test]
fn memo_controls_match_unmemoized_twin() {
    let t_dark = Tokens::default();
    let t_light = Tokens::from_look(morf::theme::Look::PaperLight);
    let mut t_big = t_dark.clone();
    t_big.size.control += 6.0;
    t_big.space.s += 4.0;
    let palettes = [&t_dark, &t_light, &t_big];

    let size = (640.0, 320.0);
    let mut memo = Bench::new(size);
    let mut oracle = Bench::new(size);
    oracle.ui.set_accessibility(true);

    #[derive(Clone, Copy)]
    struct Step {
        pal: usize,
        kv: f64,
        sv: f64,
        dv: f64,
        tv: f64,
        sel: usize,
        variant: Variant,
        tabs: bool,
        latch: bool,
        labelled: bool,
        outer_w: f32,
        btn_label: &'static str,
        hover_btn: bool,
        tab: bool,
    }
    let s0 = Step {
        pal: 0,
        kv: 0.35,
        sv: 0.60,
        dv: 0.25,
        tv: 0.0,
        sel: 0,
        variant: Variant::Solid,
        tabs: false,
        latch: false,
        labelled: false,
        outer_w: 80.0,
        btn_label: "Go",
        hover_btn: false,
        tab: false,
    };
    let steps = [
        s0,
        s0, // steady frame: every control hits memo
        Step { kv: 0.80, ..s0 },
        Step { sv: 0.15, ..s0 },
        Step {
            dv: 0.90,
            labelled: true,
            ..s0
        },
        Step {
            tv: 1.0,
            latch: true,
            ..s0
        },
        Step {
            sel: 2,
            tabs: true,
            ..s0
        },
        Step {
            variant: Variant::Outline,
            btn_label: "Stop",
            ..s0
        },
        Step {
            outer_w: 110.0,
            ..s0
        },
        Step { pal: 1, ..s0 },
        Step { pal: 2, ..s0 },
        Step {
            hover_btn: true,
            ..s0
        },
        Step {
            hover_btn: true,
            ..s0
        },
        Step { tab: true, ..s0 },
        s0,
    ];

    let make_vals = || {
        let mut tv = Recorder::new("mt", 0.0);
        tv.steps = 1;
        (
            Recorder::new("mk", 0.35),
            Recorder::new("ms", 0.60),
            Recorder::new("md", 0.25),
            tv,
            0usize,
        )
    };
    let (mut mkv, mut msv, mut mdv, mut mtv, mut msel) = make_vals();
    let (mut okv, mut osv, mut odv, mut otv, mut osel) = make_vals();

    let build_scene = |ui: &mut Ui,
                       t: &Tokens,
                       st: Step,
                       kv: &mut Recorder,
                       sv: &mut Recorder,
                       dv: &mut Recorder,
                       tv: &mut Recorder,
                       sel: &mut usize|
     -> El {
        (kv.norm, sv.norm, dv.norm, tv.norm, *sel) = (st.kv, st.sv, st.dv, st.tv, st.sel);
        let tog = toggle(ui, t, tv)
            .style(if st.latch {
                ToggleStyle::latch(Tone::Accent)
            } else {
                ToggleStyle::lamp(Tone::Accent)
            })
            .w(Len::Px(56.0))
            .el();
        let dv_el = if st.labelled {
            drag_value(ui, t, dv).labelled().el()
        } else {
            drag_value(ui, t, dv).el()
        };
        let seg = {
            let s = segmented(ui, t, "mseg", sel, &["A", "B", "C"]);
            if st.tabs { s.tabs().el() } else { s.el() }
        };
        let k_el = knob(ui, t, kv)
            .style(KnobStyle::studio())
            .el()
            .size(st.outer_w, st.outer_w);
        let s_el = slider(ui, t, sv).el().w(st.outer_w);
        let b_el = button(ui, t, "mb", "Action")
            .label(st.btn_label)
            .variant(st.variant)
            .el();
        if !ui.accessibility() {
            for e in [&k_el, &s_el, &dv_el, &b_el, &tog, &seg] {
                assert!(
                    matches!(e.kind, morf::dsl::ElKind::Memo(_, _)),
                    "control must return ElKind::Memo"
                );
            }
        }
        col([
            row([k_el, s_el, dv_el]).gap(t.space.m),
            row([b_el, tog, seg]).gap(t.space.m),
        ])
        .gap(t.space.m)
        .pad(t.space.m)
        .into_el()
    };

    let mut btn_pos = None;
    for (f, &st) in steps.iter().enumerate() {
        let t = palettes[st.pal];
        let input: Input = if st.hover_btn
            && let Some(p) = btn_pos
        {
            PointerInput {
                pos: Some(p),
                ..PointerInput::default()
            }
            .into()
        } else if st.tab {
            Input {
                keys: vec![KeyPress {
                    key: Key::Tab,
                    mods: Mods::default(),
                }],
                ..Input::default()
            }
        } else {
            Input::default()
        };
        memo.frame(input.clone(), &mut |ui| {
            build_scene(ui, t, st, &mut mkv, &mut msv, &mut mdv, &mut mtv, &mut msel)
        });
        oracle.frame(input, &mut |ui| {
            build_scene(ui, t, st, &mut okv, &mut osv, &mut odv, &mut otv, &mut osel)
        });
        btn_pos = Some(centre(memo.rect("mb")));
        assert_eq!(
            format!("{:?}", memo.ui.scene().commands),
            format!("{:?}", oracle.ui.scene().commands),
            "frame {f}: memoized control diverged from unmemoized oracle",
        );
        for id in [
            "mk", "ms", "md", "mb", "mt", "mseg", "mseg:0", "mseg:1", "mseg:2",
        ] {
            assert_eq!(
                memo.ui.rect(id),
                oracle.ui.rect(id),
                "frame {f}: rect mismatch for {id}"
            );
        }
    }
}

#[test]
fn wedge_pan_wedges_and_fader_meter_memo_match_unmemoized_oracle() {
    let palettes = [Tokens::graphite(), Tokens::studio(), Tokens::obsidian()];
    let mut memo = Bench::new((420.0, 260.0));
    let mut oracle = Bench::new((420.0, 260.0));
    oracle.ui.set_accessibility(true);

    let (mut mw, mut mp, mut mf) = (
        Recorder::new("mw", 0.5),
        Recorder::new("mp", 0.5),
        Recorder::new("mf", 0.8),
    );
    let (mut ow, mut op, mut of) = (
        Recorder::new("mw", 0.5),
        Recorder::new("mp", 0.5),
        Recorder::new("mf", 0.8),
    );

    let steps = [
        (0usize, 0.5, 0.5, 0.83, [0.0f32, 0.0]),
        (0, 0.72, 0.25, 0.60, [0.70, 0.55]),
        (0, 0.20, 0.80, 0.90, [0.95, 0.88]),
        (1, 0.20, 0.80, 0.90, [0.95, 0.88]),
        (2, 0.50, 0.50, 0.50, [0.40, 0.45]),
        (0, 0.50, 0.50, 0.83, [0.0, 0.0]),
    ];

    for (f, &(pal, wv, pv, fv, peaks)) in steps.iter().enumerate() {
        let t = &palettes[pal];
        mw.norm = wv;
        mp.norm = pv;
        mf.norm = fv;
        ow.norm = wv;
        op.norm = pv;
        of.norm = fv;
        let build = |ui: &mut Ui, w: &mut Recorder, p: &mut Recorder, fm: &mut Recorder| {
            let w_el = wedge(ui, t, w).split(0.5).el().size(120.0, 18.0);
            let p_el = pan_wedges(ui, t, p).el().size(100.0, 18.0);
            let fm_el = fader_meter(ui, t, fm, peaks).el().size(28.0, 140.0);
            if !ui.accessibility() {
                for e in [&w_el, &p_el, &fm_el] {
                    assert!(
                        matches!(e.kind, morf::dsl::ElKind::Memo(_, _)),
                        "new studio primitive must return ElKind::Memo"
                    );
                }
            }
            row([col([w_el, p_el]).gap(8.0), fm_el])
                .gap(12.0)
                .pad(12.0)
                .into_el()
        };
        memo.frame(Input::default(), &mut |ui| {
            build(ui, &mut mw, &mut mp, &mut mf)
        });
        oracle.frame(Input::default(), &mut |ui| {
            build(ui, &mut ow, &mut op, &mut of)
        });
        assert_eq!(
            format!("{:?}", memo.ui.scene().commands),
            format!("{:?}", oracle.ui.scene().commands),
            "frame {f}: wedge/pan_wedges/fader_meter memo diverged from oracle"
        );
    }
}
