#![forbid(unsafe_code)]
//! `morf-kit-overlay`: components that float above the editor or dock beside it. A select (a
//! trigger with a menu pinned under it), a menu pinned under any anchor, and a drawer — all
//! token-styled via [`Tokens::chrome`].

pub mod file_actions;

pub use file_actions::{FilePathAction, FilePathMenuActions, file_path_menu};

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{
    A11y, Align, CanvasKey, Color, Draw, El, Key, Len, Path, block, canvas_keyed, col, row, spacer,
};
use morf_kit::paint::{box_fade, solid};
use morf_kit::{Face, Family, Response, Tokens, Tone, Type, activated, ink_text, rule};

#[derive(Debug, Default)]
struct Open(bool);

/// Crisp vector chevron triangle (never falls back to font tofu boxes).
#[must_use]
pub fn chevron(open: bool, color: Color) -> El {
    let key = CanvasKey::new(0x6368_6576).bool(open).color(color).finish();
    canvas_keyed(key, move |r| {
        let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let (hw, hh) = (r.w * 0.34, r.h * 0.22);
        let mut p = Path::new();
        if open {
            p.move_to(Point::new(cx - hw, cy + hh));
            p.line_to(Point::new(cx, cy - hh));
            p.line_to(Point::new(cx + hw, cy + hh));
        } else {
            p.move_to(Point::new(cx - hw, cy - hh));
            p.line_to(Point::new(cx + hw, cy - hh));
            p.line_to(Point::new(cx, cy + hh));
        }
        p.close();
        vec![Draw::fill(p, solid(color))]
    })
    .size(10.0, 10.0)
    .fixed()
}

/// One popup item row. Does NOT set `w(Len::Fill)` because the enclosing pinned `col` already uses
/// `Align::Stretch` + `min_w(anchor_width)`; setting `Len::Fill` on children inside a pinned overlay
/// would stretch the popup across the entire root viewport width.
fn popup_item(ui: &mut Ui, t: &Tokens, id: &str, text: &str, lit: bool, role: &'static str) -> El {
    let pc = t.chrome.popup;
    let hovered = morf_kit::hover(ui, t, id);
    let accent = t.tone(pc.active_fill);
    let (fill, ink): (morf::prelude::Fill, Color) = if lit {
        if t.chrome.gradient_accent {
            (
                box_fade(90.0, accent.mix(t.tone(Tone::Well), 0.58), accent),
                t.tone(Tone::Ink),
            )
        } else {
            (accent.into(), t.tone(pc.active_ink))
        }
    } else {
        (
            t.tone(pc.fill).mix(t.tone(pc.hover_fill), hovered).into(),
            t.tone(pc.ink).mix(accent, hovered * 0.5),
        )
    };
    let mut parts = Vec::with_capacity(2);
    if lit && t.chrome.gradient_accent {
        parts.push(block(t.stroke.bold, Len::Fill).fill(accent).fixed());
    }
    parts.push(ink_text(t, text, Type::Label, Face::Body, ink));
    let pad_l = if lit && t.chrome.gradient_accent {
        t.space.xs
    } else {
        t.space.s
    };
    row(parts)
        .gap(t.space.xs)
        .align(Align::Center)
        .h(t.size.control)
        .pad((pad_l, 0.0))
        .radius(t.chrome.field.radius)
        .fill(fill)
        .a11y(A11y::new(text, role))
        .focusable()
        .id(id)
}

fn popup_box(t: &Tokens, items: Vec<El>, anchor: &str, id: String, width: f32) -> El {
    let pc = t.chrome.popup;
    let mut el = col(items)
        .gap(t.space.hair)
        .pad(t.space.xxs)
        .align(Align::Stretch)
        .min_w(width)
        .radius(pc.radius)
        .fill(t.tone(pc.fill));
    if t.chrome.gradient_accent {
        el = el.stroke(t.tone(Tone::Accent).with_alpha(0.55), t.stroke.hairline);
    } else if let Some(b) = pc.border
        && pc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), pc.border_width);
    }
    el.id(id).pin(anchor)
}

/// A trigger showing `options[selected]`; a press opens the options in a menu pinned under it
/// (flipping above near the bottom edge). Picking one, Escape or a press outside closes it.
/// Option `i` has the id `"{id}:{i}"` and the menu `"{id}:menu"`.
pub fn select(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    selected: &mut usize,
    options: &[&str],
) -> Response {
    let (opt, menu_id) = (|i: usize| format!("{id}:{i}"), format!("{id}:menu"));
    let trigger = activated(ui, id);
    let picked = (0..options.len()).find(|&i| activated(ui, opt(i)));
    let dismissed = ui.dismissed(&[id, menu_id.as_str()]);
    let before = *selected;
    let open = {
        let st = ui.local::<Open>(id);
        if st.0 {
            if let Some(i) = picked {
                *selected = i;
                st.0 = false;
            } else if trigger || dismissed {
                st.0 = false;
            }
        } else if trigger && !options.is_empty() {
            st.0 = true;
        }
        st.0
    };
    if open && ui.focused(id) {
        for k in ui.keys() {
            match k.key {
                Key::Up => *selected = selected.saturating_sub(1),
                Key::Down => *selected = (*selected + 1).min(options.len().saturating_sub(1)),
                _ => {}
            }
        }
    }
    let hovered = morf_kit::hover(ui, t, id);
    let shown = options.get(*selected).copied().unwrap_or_default();
    let fc = t.chrome.field;
    let base_fill = if t.family() == Family::Studio {
        t.tone(Tone::Well)
    } else {
        t.tone(fc.fill)
    };
    let fill = base_fill.mix(t.tone(fc.hover_fill), hovered * 0.5);
    let chev_ink = if open {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim)
    };
    let mut el = row([
        ink_text(t, shown, Type::Label, Face::Body, t.tone(fc.ink)),
        spacer(),
        chevron(open, chev_ink),
    ])
    .gap(t.space.xs)
    .align(Align::Center)
    .h(t.size.control)
    .pad((t.space.s, 0.0))
    .radius(fc.radius)
    .fill(fill);
    if open {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), fc.border_width);
    }
    el = el
        .a11y(A11y::new(shown, "combobox").value(if open { "expanded" } else { "collapsed" }))
        .focusable()
        .id(id);
    if open {
        let items: Vec<El> = options
            .iter()
            .enumerate()
            .map(|(i, s)| popup_item(ui, t, &opt(i), s, i == *selected, "option"))
            .collect();
        let width = ui.rect(id).map_or(t.size.knob * 2.0, |r| r.w);
        el.children.push(popup_box(t, items, id, menu_id, width));
    }
    Response {
        changed: *selected != before,
        submitted: picked.is_some(),
        el,
    }
}

/// A menu of `items` pinned under the element `anchor` while `*open`. Picking item `i` returns
/// `Some(i)` and closes it; Escape or a press outside the anchor and the menu closes it. Item `i`
/// has the id `"{anchor}:{i}"` and the menu `"{anchor}:menu"`.
pub fn menu(
    ui: &mut Ui,
    t: &Tokens,
    anchor: &str,
    open: &mut bool,
    items: &[&str],
) -> (El, Option<usize>) {
    let (opt, id) = (|i: usize| format!("{anchor}:{i}"), format!("{anchor}:menu"));
    if !*open || items.is_empty() {
        *open = false;
        return (El::empty(), None);
    }
    let picked = (0..items.len()).find(|&i| activated(ui, opt(i)));
    if picked.is_some() || ui.dismissed(&[anchor, id.as_str()]) {
        *open = false;
        return (El::empty(), picked);
    }
    let rows: Vec<El> = items
        .iter()
        .enumerate()
        .map(|(i, s)| popup_item(ui, t, &opt(i), s, false, "menuitem"))
        .collect();
    let width = ui.rect(anchor).map_or(t.size.knob * 2.0, |r| r.w);
    let el = popup_box(t, rows, anchor, id, width).a11y(A11y::new(anchor, "menu"));
    (el, None)
}

/// A drawer docked under the content it belongs to: `title` and `actions` over a rule, then
/// `body` in a column that scrolls under `"{id}.body"`. The panel is `id`.
#[must_use]
pub fn drawer(t: &Tokens, id: &str, title: &str, actions: Vec<El>, body: Vec<El>) -> El {
    let pc = t.chrome.panel;
    let mut head = vec![
        ink_text(t, title, Type::Label, Face::Head, t.tone(Tone::Ink)),
        spacer(),
    ];
    head.extend(actions);
    let mut el = col([
        row(head)
            .gap(t.space.s)
            .align(Align::Center)
            .h(t.size.control),
        rule(t),
        col(body)
            .gap(t.space.s)
            .align(Align::Stretch)
            .grow(1.0)
            .basis(0.0)
            .scroll()
            .id(format!("{id}.body")),
    ])
    .gap(t.space.s)
    .pad(t.space.m)
    .align(Align::Stretch)
    .w(Len::Fill)
    .radius(pc.radius)
    .fill(t.tone(Tone::Raised));
    if let Some(b) = pc.border
        && pc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), pc.border_width);
    }
    el.id(id)
}

fn clamp_modal_axis(viewport: f32, preferred: f32, min: f32, margin: f32) -> f32 {
    if !viewport.is_finite() || viewport <= 0.0 {
        return 0.0;
    }
    let clean_margin = if margin.is_finite() {
        margin.max(0.0)
    } else {
        0.0
    };
    let available = (viewport - 2.0 * clean_margin).max(0.0);
    let clean_min = if min.is_finite() { min.max(0.0) } else { 0.0 };
    let floor = clean_min.min(available);
    let pref = if preferred.is_nan() { floor } else { preferred };
    pref.clamp(floor, available)
}

/// Computes viewport-safe `(width, height)` bounds for a modal or dialog surface.
///
/// Leaves `margin` pixels on each edge (`available = (viewport - 2 * margin).max(0.0)`), clamps
/// `preferred` into `min.min(available)..=available` per axis, and sanitizes non-finite or
/// negative inputs so the returned dimensions are always finite and non-negative without panicking.
#[must_use]
pub fn clamped_modal_bounds(
    viewport: (f32, f32),
    preferred: (f32, f32),
    min: (f32, f32),
    margin: f32,
) -> (f32, f32) {
    (
        clamp_modal_axis(viewport.0, preferred.0, min.0, margin),
        clamp_modal_axis(viewport.1, preferred.1, min.1, margin),
    )
}
