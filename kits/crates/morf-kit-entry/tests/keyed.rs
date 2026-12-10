//! The entry's body canvas is keyed (`canvas_keyed`): a warm `Ui` reuses last frames' draws. Oracle: the same
//! element tree painted by a fresh `Ui`, whose cache is empty, so it draws afresh. Each frame changes one input
//! the body reads (text, caret, selection, scroll, preedit, secret, placeholder, theme) or repeats a state, and the
//! two must paint the same commands.

mod common;

use common::{NOTEHEAD, music_face};
use morf::prelude::{
    Button, Buttons, Ime, Input, IntoEl, Key, KeyPress, Mods, PointerInput, Size, Ui, Vec2, col,
};
use morf_kit::testing::centre;
use morf_kit::{Faces, Tokens};
use morf_kit_entry::{EntryOpts, entry};

fn key(key: Key, shift: bool, ctrl: bool) -> Input {
    Input {
        keys: vec![KeyPress {
            key,
            mods: Mods {
                shift,
                ctrl,
                ..Mods::default()
            },
        }],
        ..Input::default()
    }
}

fn pointer(at: Vec2, down: bool, pressed: Option<Button>, released: Option<Button>) -> Input {
    PointerInput {
        pos: Some(at),
        down: Buttons {
            primary: down,
            ..Buttons::default()
        },
        pressed,
        released,
        ..PointerInput::default()
    }
    .into()
}

#[test]
fn keyed_entry_paints_what_a_fresh_ui_paints() {
    let mut base = Tokens::default();
    let f = Some(music_face());
    base.fonts = Faces {
        body: f.clone(),
        mono: f.clone(),
        head: f.clone(),
        brand: f.clone(),
        icons: f.clone(),
        music: f,
    };
    let mut themes = vec![base.clone(); 7];
    themes[1].color.accent = themes[1].color.danger;
    themes[2].color.ink = themes[2].color.accent;
    themes[3].text.label += 2.0;
    themes[4].space.xs += 2.0;
    themes[5].stroke.regular += 1.0;
    themes[6].fonts.body = None;
    let size = Size::new(base.size.knob * 3.0, base.size.knob * 1.5);
    let mut warm = Ui::default();
    let mut value = String::new();
    let mut f = 0;
    // One frame; returns the entry's centre.
    let mut step = |input: Input, theme: usize, secret: bool, value: &mut String| -> Vec2 {
        let t = &themes[theme];
        let opts = EntryOpts {
            secret,
            placeholder: format!("{NOTEHEAD}{NOTEHEAD}"),
            ..EntryOpts::default()
        };
        warm.begin_frame(input, size, 1.0 / 60.0);
        let el = col([entry(&mut warm, t, "e", value, &opts).el])
            .pad(t.space.s)
            .into_el();
        warm.end_frame(el.clone());
        let mut fresh = Ui::default();
        fresh
            .frame(el, Some(size), Input::default(), 1.0 / 60.0)
            .expect("fresh frame");
        assert_eq!(
            format!("{:?}", warm.scene().commands),
            format!("{:?}", fresh.scene().commands),
            "frame {f}: the entry painted stale draws"
        );
        f += 1;
        centre(warm.rect("e").expect("entry laid out"))
    };
    // The placeholder, idle and on every theme.
    let mut at = Vec2::ZERO;
    for theme in [0, 0, 1, 2, 3, 4, 6, 0] {
        at = step(Input::default(), theme, false, &mut value);
    }
    // Focus: a click.
    for input in [
        pointer(at, false, None, None),
        pointer(at, true, Some(Button::Primary), None),
        pointer(at, false, None, Some(Button::Primary)),
    ] {
        step(input, 0, false, &mut value);
    }
    let notes = |n: usize| -> String { std::iter::repeat_n(NOTEHEAD, n).collect() };
    // Typing past the width scrolls; then caret moves, a selection, a preedit, secret and themes under focus.
    for input in [
        Input {
            text: notes(3),
            ..Input::default()
        },
        Input::default(),
        Input {
            text: format!("1{}", notes(30)),
            ..Input::default()
        },
        Input::default(),
        key(Key::Left, false, false),
        key(Key::Left, false, false),
        key(Key::Home, false, false),
        key(Key::Right, true, false),
        key(Key::Right, true, false),
        Input::default(),
        key(Key::Right, false, false),
        Input {
            ime: vec![Ime::Preedit(notes(2))],
            ..Input::default()
        },
        Input {
            ime: vec![Ime::Preedit(notes(3))],
            ..Input::default()
        },
        Input {
            ime: vec![Ime::Clear],
            ..Input::default()
        },
        key(Key::End, false, false),
    ] {
        step(input, 0, false, &mut value);
    }
    for (theme, secret) in [
        (0, true),
        (0, true),
        (0, false),
        (1, false),
        (2, false),
        (3, false),
        (4, false),
        (5, false),
        (6, false),
        (0, false),
    ] {
        step(Input::default(), theme, secret, &mut value);
    }
    assert!(value.chars().count() > 30, "typed: {value:?}");
}
