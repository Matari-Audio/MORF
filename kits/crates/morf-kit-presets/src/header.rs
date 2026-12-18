//! Compact native MORF 2 preset header bar with Prev/Next navigation, dirty indicator, favorite
//! toggle, Save, Init, and optional A/B comparison toggle.

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

use crate::{ButtonStyle, preset_button, vrule};

/// Actions emitted by [`preset_header`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetHeaderAction {
    Prev,
    Next,
    ToggleBrowser,
    ToggleFavorite,
    Save,
    Init,
    ToggleAb,
}

/// Configuration for [`preset_header`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetHeaderSpec<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub dirty: bool,
    pub favorite: bool,
    pub browser_open: bool,
    pub show_ab: bool,
    pub active_slot_b: bool,
    pub subtitle: Option<&'a str>,
}

impl<'a> PresetHeaderSpec<'a> {
    #[must_use]
    pub const fn new(id: &'a str, title: &'a str) -> Self {
        Self {
            id,
            title,
            dirty: false,
            favorite: false,
            browser_open: false,
            show_ab: false,
            active_slot_b: false,
            subtitle: None,
        }
    }
}

/// Render a compact preset header bar and return its element plus any triggered action.
pub fn preset_header(
    ui: &mut Ui,
    t: &Tokens,
    spec: &PresetHeaderSpec<'_>,
) -> (El, Option<PresetHeaderAction>) {
    let mut action: Option<PresetHeaderAction> = None;

    let prev_id = format!("{}.prev", spec.id);
    let next_id = format!("{}.next", spec.id);
    let title_id = format!("{}.title", spec.id);
    let fav_id = format!("{}.favorite", spec.id);
    let save_id = format!("{}.save", spec.id);
    let init_id = format!("{}.init", spec.id);
    let ab_id = format!("{}.ab", spec.id);

    let (prev_el, prev_hit) = preset_button(
        ui,
        t,
        &prev_id,
        "<",
        "Previous preset",
        ButtonStyle::Neutral,
    );
    if prev_hit {
        action = Some(PresetHeaderAction::Prev);
    }

    let (next_el, next_hit) =
        preset_button(ui, t, &next_id, ">", "Next preset", ButtonStyle::Neutral);
    if next_hit {
        action = Some(PresetHeaderAction::Next);
    }

    let (title_el, title_hit) = title_trigger(ui, t, &title_id, spec);
    if title_hit {
        action = Some(PresetHeaderAction::ToggleBrowser);
    }

    let fav_label = if spec.favorite { "★" } else { "☆" };
    let fav_style = if spec.favorite {
        ButtonStyle::Primary
    } else {
        ButtonStyle::Ghost
    };
    let (fav_el, fav_hit) = preset_button(ui, t, &fav_id, fav_label, "Toggle favorite", fav_style);
    if fav_hit {
        action = Some(PresetHeaderAction::ToggleFavorite);
    }

    let save_style = if spec.dirty {
        ButtonStyle::Primary
    } else {
        ButtonStyle::Neutral
    };
    let (save_el, save_hit) = preset_button(ui, t, &save_id, "Save", "Save preset", save_style);
    if save_hit {
        action = Some(PresetHeaderAction::Save);
    }

    let (init_el, init_hit) = preset_button(
        ui,
        t,
        &init_id,
        "Init",
        "Initialize preset",
        ButtonStyle::Neutral,
    );
    if init_hit {
        action = Some(PresetHeaderAction::Init);
    }

    let mut items = vec![
        prev_el,
        next_el,
        title_el,
        fav_el,
        vrule(t),
        save_el,
        init_el,
    ];

    if spec.show_ab {
        let ab_label = if spec.active_slot_b { "B" } else { "A" };
        let ab_style = if spec.active_slot_b {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Neutral
        };
        let (ab_el, ab_hit) =
            preset_button(ui, t, &ab_id, ab_label, "Toggle A/B comparison", ab_style);
        if ab_hit {
            action = Some(PresetHeaderAction::ToggleAb);
        }
        items.push(vrule(t));
        items.push(ab_el);
    }

    let bar = row(items)
        .gap(t.space.xs)
        .align(Align::Center)
        .pad((t.space.xs, t.space.xxs))
        .radius(t.radius.panel)
        .fill(t.tone(Tone::Surface))
        .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
        .id(spec.id);

    (bar, action)
}

fn title_trigger(ui: &mut Ui, t: &Tokens, id: &str, spec: &PresetHeaderSpec<'_>) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let fc = t.chrome.field;
    let fill = t
        .tone(fc.fill)
        .mix(t.tone(fc.hover_fill), h * 0.6)
        .mix(t.tone(Tone::Well), p * 0.2);

    let mut children = Vec::with_capacity(4);
    let display_title = if spec.dirty {
        format!("{}*", spec.title)
    } else {
        spec.title.to_owned()
    };
    children.push(
        ink_text(
            t,
            &display_title,
            Type::Label,
            Face::Head,
            t.tone(Tone::Ink),
        )
        .lines(1)
        .min_w(0.0),
    );
    if let Some(sub) = spec.subtitle
        && !sub.is_empty()
    {
        children.push(
            ink_text(t, sub, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .lines(1)
                .min_w(0.0),
        );
    }
    children.push(spacer());
    children.push(
        ink_text(
            t,
            if spec.browser_open { "^" } else { "v" },
            Type::Caption,
            Face::Mono,
            t.tone(if spec.browser_open {
                Tone::Accent
            } else {
                Tone::Dim
            }),
        )
        .lines(1),
    );

    let mut el = row(children)
        .gap(t.space.xs)
        .align(Align::Center)
        .h(t.size.control)
        .min_w(t.size.knob * 1.6)
        .grow(1.0)
        .pad((t.space.s, 0.0))
        .radius(fc.radius)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(spec.title, "button").value(if spec.browser_open {
            "expanded"
        } else {
            "collapsed"
        }))
        .focusable()
        .id(id);

    if spec.browser_open || ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), fc.border_width);
    }

    (el, clicked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Input;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn header_emits_all_actions() {
        let tokens = Tokens::default();
        let spec = PresetHeaderSpec {
            id: "hdr",
            title: "Sub Bass",
            dirty: true,
            favorite: false,
            browser_open: false,
            show_ab: true,
            active_slot_b: false,
            subtitle: Some("Factory"),
        };
        let mut bench = Bench::new((640.0, 64.0));
        let mut last = None;

        let step = |ui: &mut Ui, last: &mut Option<PresetHeaderAction>| {
            let (el, act) = preset_header(ui, &tokens, &spec);
            *last = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| step(ui, &mut last));

        let cases = [
            ("hdr.prev", PresetHeaderAction::Prev),
            ("hdr.next", PresetHeaderAction::Next),
            ("hdr.title", PresetHeaderAction::ToggleBrowser),
            ("hdr.favorite", PresetHeaderAction::ToggleFavorite),
            ("hdr.save", PresetHeaderAction::Save),
            ("hdr.init", PresetHeaderAction::Init),
            ("hdr.ab", PresetHeaderAction::ToggleAb),
        ];

        for (btn_id, expected) in cases {
            let pos = centre(bench.rect(btn_id));
            bench.click(pos, &mut |ui| step(ui, &mut last));
            assert_eq!(last, Some(expected), "clicked {btn_id}");
        }
    }

    #[test]
    fn header_hides_ab_button_when_disabled() {
        let tokens = Tokens::default();
        let spec = PresetHeaderSpec::new("hdr", "Clean");
        let mut bench = Bench::new((520.0, 64.0));

        bench.frame(Input::default(), &mut |ui| {
            preset_header(ui, &tokens, &spec).0
        });

        assert!(bench.ui.rect("hdr.title").is_some());
        assert!(bench.ui.rect("hdr.ab").is_none());
    }
}
