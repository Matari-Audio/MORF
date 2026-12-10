//! The data and prim canvases are keyed (`canvas_keyed`): a warm `Ui` reuses last frames' draws. Oracle: the same
//! element tree painted by a fresh `Ui`, whose cache is empty, so it draws every canvas afresh. Each frame changes
//! one input a drawing reads, or returns to the first state, and the two must paint the same commands.

mod common;

use std::sync::Arc;

use common::{NOTEHEAD, music_face};
use morf::prelude::{El, Input, IntoEl, Size, Ui, col, row};
use morf_kit::{Face, Ink, Shape, Tokens, Tone, art, glyph, vertical_label};
use morf_kit_data::{Ballistics, MeterStyle, curve, meter, ruler, tiles, waveform};

/// Every input the drawings read. Each step of the test changes one field.
#[derive(Clone, PartialEq)]
struct State {
    theme: usize,
    level: f32,
    hold: f32,
    muted: bool,
    ramp: f32,
    ramp_top: f32,
    span: f32,
    peak: Tone,
    point: f32,
    curve_tone: Tone,
    width: f32,
    tile: f32,
    tile_tone: Tone,
    sliver: f32,
    tick_at: f32,
    tick_text: usize,
    dot_r: f32,
    line_y: f32,
    closed: bool,
    contour_x: f32,
    ink: Ink,
    snap: bool,
    art_side: f32,
    art_view: f32,
    glyph_ink: Tone,
    glyph_ch: char,
    label: usize,
    label_tone: Tone,
}

fn s0() -> State {
    State {
        theme: 0,
        level: -12.0,
        hold: -6.0,
        muted: false,
        ramp: 0.35,
        ramp_top: 1.0,
        sliver: 0.0005,
        art_side: 48.0,
        art_view: 24.0,
        glyph_ch: NOTEHEAD,
        span: 0.6,
        peak: Tone::Accent,
        point: 0.5,
        curve_tone: Tone::Ink,
        width: 2.0,
        tile: 0.4,
        tile_tone: Tone::Accent,
        tick_at: 0.25,
        tick_text: 1,
        dot_r: 3.0,
        line_y: 4.0,
        closed: false,
        contour_x: 12.0,
        ink: Ink::Tone(Tone::Ink),
        snap: false,
        glyph_ink: Tone::Ink,
        label: 2,
        label_tone: Tone::Dim,
    }
}

/// The default tokens with the music face in every font slot, then copies that each change one thing.
fn themes() -> Vec<Tokens> {
    let mut base = Tokens::default();
    let f = Some(music_face());
    base.fonts = morf_kit::Faces {
        body: f.clone(),
        mono: f.clone(),
        head: f.clone(),
        brand: f.clone(),
        icons: f.clone(),
        music: f,
    };
    let edit = |f: fn(&mut Tokens)| {
        let mut t = base.clone();
        f(&mut t);
        t
    };
    vec![
        base.clone(),
        edit(|t| t.stroke.hairline += 1.0),
        edit(|t| t.space.hair += 2.0),
        edit(|t| t.space.xxs += 2.0),
        edit(|t| t.text.caption += 3.0),
        edit(|t| t.size.icon += 4.0),
        edit(|t| t.color.dim = t.color.accent),
        edit(|t| t.fonts.body = None),
        edit(|t| t.fonts.icons = None),
        edit(|t| t.text.micro -= 2.0),
        edit(|t| t.space.m += 4.0),
        edit(|t| t.space.xs += 2.0),
    ]
}

fn notes(n: usize) -> String {
    std::iter::repeat_n(NOTEHEAD, n).collect()
}

fn tree(t: &Tokens, s: &State) -> El {
    let mut b = Ballistics::new(-60.0);
    (b.shown, b.hold) = (s.level, s.hold);
    let mut style = MeterStyle::peak();
    (style.ramp[2].0, style.ramp[3].0) = (s.ramp, s.ramp_top);
    let spans: Arc<[[f32; 4]]> = Arc::from([
        [-0.5, 0.5, -0.2, 0.2],
        [-s.span, s.span, -0.1, 0.1],
        [-0.3, 0.9, -0.3, 0.3],
    ]);
    let pts: Arc<[(f32, f32)]> = Arc::from([(0.0, 0.2), (0.5, s.point), (1.0, 0.8)]);
    let boxes: Arc<[[f32; 4]]> = Arc::from([
        [0.1, 0.3, 0.2, 0.5],
        [0.5, 0.5 + s.tile, 0.4, 0.9],
        [0.95, 0.95 + s.sliver, 0.1, 0.9],
    ]);
    let shapes = vec![
        Shape::Dot {
            at: (6.0, 6.0),
            r: s.dot_r,
            ink: s.ink,
            alpha: 1.0,
        },
        Shape::Line {
            pts: vec![(0.0, 10.0), (8.0, s.line_y), (16.0, 10.0)],
            width: 1.5,
            closed: s.closed,
            ink: Ink::Tone(Tone::Accent),
            alpha: 1.0,
        },
        Shape::Fill {
            contours: vec![vec![(s.contour_x, 2.0), (20.0, 2.0), (20.0, 8.0)]],
            ink: Ink::Series(2),
            alpha: 0.8,
        },
    ];
    let cell = |el: El| el.size(60.0, 40.0);
    col([
        row([
            meter(t, b).style(style).muted(s.muted).el().h(60.0),
            cell(waveform(t, spans).peak(s.peak).el()),
            cell(curve(t, pts, s.curve_tone, s.width)),
            cell(tiles(t, boxes, s.tile_tone)),
        ])
        .gap(4.0),
        ruler(t, vec![(s.tick_at, notes(s.tick_text)), (0.7, notes(1))]).w(200.0),
        row([
            art(
                t,
                shapes,
                (s.art_view, s.art_view / 2.0),
                (s.art_side, s.art_side / 2.0),
                s.snap,
            ),
            glyph(t, s.glyph_ch, t.tone(s.glyph_ink), 24.0),
            vertical_label(t, &notes(s.label), Face::Body, s.label_tone).size(24.0, 60.0),
            // Too long for its rail even at the micro size: shrunk to it, then cut.
            vertical_label(t, &notes(20), Face::Body, s.label_tone).size(12.0, 40.0),
        ])
        .gap(4.0),
    ])
    .gap(4.0)
    .pad(6.0)
    .into_el()
}

#[test]
fn keyed_data_components_paint_what_a_fresh_ui_paints() {
    let themes = themes();
    let base = s0();
    let edits: Vec<fn(&mut State)> = vec![
        |s| s.level = -3.0,
        |s| s.hold = -1.0,
        |s| s.muted = true,
        |s| s.ramp = 0.5,
        |s| s.ramp_top = 0.9,
        |s| s.span = 0.9,
        |s| s.peak = Tone::Danger,
        |s| s.point = 0.1,
        |s| s.curve_tone = Tone::Accent,
        |s| s.width = 3.0,
        |s| s.tile = 0.2,
        |s| s.tile_tone = Tone::Warning,
        |s| s.sliver = 0.001,
        |s| s.tick_at = 0.4,
        |s| s.tick_text = 2,
        |s| s.dot_r = 4.0,
        |s| s.line_y = 1.0,
        |s| s.closed = true,
        |s| s.contour_x = 10.0,
        |s| s.ink = Ink::Tone(Tone::Danger),
        |s| s.snap = true,
        |s| s.art_side = 60.0,
        |s| s.art_view = 30.0,
        |s| s.glyph_ink = Tone::Accent,
        |s| s.glyph_ch = 'A',
        |s| s.label = 3,
        |s| s.label_tone = Tone::Ink,
    ];
    // The first state, then each edit and back, then each theme and back.
    let mut steps = vec![base.clone(), base.clone()];
    for e in &edits {
        let mut s = base.clone();
        e(&mut s);
        steps.extend([s, base.clone()]);
    }
    for theme in 1..themes.len() {
        steps.extend([
            State {
                theme,
                ..base.clone()
            },
            base.clone(),
        ]);
    }
    let size = Size::new(320.0, 220.0);
    let mut warm = Ui::default();
    for (f, st) in steps.iter().enumerate() {
        let el = tree(&themes[st.theme], st);
        warm.frame(el.clone(), Some(size), Input::default(), 1.0 / 60.0)
            .expect("warm frame");
        let mut fresh = Ui::default();
        fresh
            .frame(el, Some(size), Input::default(), 1.0 / 60.0)
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", warm.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "frame {f}: a keyed component painted stale draws"
        );
    }
}
