//! The canonical containers. Each owns its plane, padding and gaps, so a view states what belongs
//! together and never spells out a gap, a fill or a border.
//!
//! Planes are inherited: a [`card`] in a [`card`] steps up, a [`well`] in a [`well`] steps back, and
//! [`group`], [`strip`], [`rack`] and [`section`] paint nothing. Distances follow [`Rhythm`]
//! (4/8/16/24 on an 8 px grid): the closer two things are, the more they belong together.
//!
//! [`Rhythm`]: crate::Rhythm

use morf::dsl::Radius;
use morf::prelude::{Align, El, Justify, PlaneRole, col, row, spacer};

use crate::plane::{Role, Skin, concentric};
use crate::prim::ink_text;
use crate::tokens::{Face, RadiusRole, Tokens, Tone, Type};

/// Caps the corners of every surface inside `children` so they stay concentric with a parent of
/// radius `outer` across `pad`, or as round as a control (`floor`) where that would leave them
/// squarer than the buttons beside them. Descends through plain layout, adding its padding; a memoized subtree
/// keeps its own corners.
fn nest_radii(children: &mut [El], outer: f32, pad: f32, floor: f32) {
    let limit = concentric(outer, pad).max(floor.min(outer));
    for el in children {
        let inset = el.pad.iter().copied().fold(f32::INFINITY, f32::min);
        if el.plane == PlaneRole::Inherit {
            nest_radii(&mut el.children, outer, pad + inset, floor);
        } else if let Some(Radius::Px(r)) = el.style.radius
            && r > limit
        {
            el.style.radius = Some(Radius::Px(limit));
            nest_radii(&mut el.children, limit, inset, floor);
        }
    }
}

/// Finishes `el` as a surface of `role`, with everything inside it concentric.
fn surface(t: &Tokens, role: Role, el: El, pad: f32) -> El {
    let mut el = Skin::new(role).apply(t, el.pad(pad));
    if let Some(Radius::Px(outer)) = el.style.radius {
        nest_radii(
            &mut el.children,
            outer,
            pad,
            t.radius_for(RadiusRole::Control),
        );
    }
    el
}

/// A titled region with no fill of its own: whitespace separates it from the next one.
#[must_use]
pub fn section(t: &Tokens, title: impl Into<String>, body: impl IntoIterator<Item = El>) -> El {
    section_with(t, title, "", body)
}

/// A [`section`] with a line under its title; an empty `subtitle` leaves it out.
#[must_use]
pub fn section_with(
    t: &Tokens,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    body: impl IntoIterator<Item = El>,
) -> El {
    col([heading(t, title, subtitle), group(t, body)])
        .align(Align::Stretch)
        .pad((0.0, 0.0, t.rhythm().section, 0.0))
}

/// A title over an optional subtitle, with the room of a sibling below: it belongs to its content.
#[must_use]
pub fn heading(t: &Tokens, title: impl Into<String>, subtitle: impl Into<String>) -> El {
    titled(t, Type::Title, title.into(), subtitle.into()).pad((0.0, 0.0, t.rhythm().peer, 0.0))
}

/// A [`heading`] for one row of a list: label sized, nothing below it.
#[must_use]
pub fn item_heading(t: &Tokens, title: impl Into<String>, subtitle: impl Into<String>) -> El {
    titled(t, Type::Label, title.into(), subtitle.into())
}

fn titled(t: &Tokens, ty: Type, title: String, subtitle: String) -> El {
    let mut lines = vec![
        ink_text(t, title, ty, Face::Head, t.tone(Tone::Ink))
            .lines(1)
            .min_w(0.0),
    ];
    if !subtitle.trim().is_empty() {
        lines.push(
            ink_text(t, subtitle, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .wrap_text()
                .min_w(0.0),
        );
    }
    col(lines).gap(t.rhythm().pair).align(Align::Stretch)
}

/// A surface one plane above whatever it is placed on, children in a column.
#[must_use]
pub fn card(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    let r = t.rhythm();
    let body = col(children).gap(r.peer).align(Align::Stretch);
    surface(t, Role::Group, body, r.group)
}

/// A recessed ground for plots, lanes and lists.
#[must_use]
pub fn well(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    let r = t.rhythm();
    let body = col(children).gap(r.pair).align(Align::Stretch);
    surface(t, Role::Inset, body, r.peer)
}

/// Things that belong together, by distance alone: no fill, no padding.
#[must_use]
pub fn group(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    col(children).gap(t.rhythm().peer).align(Align::Stretch)
}

/// Sibling controls on one line; wraps when they do not fit.
#[must_use]
pub fn strip(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    row(children)
        .gap(t.rhythm().peer)
        .align(Align::Center)
        .wrap()
}

/// Sibling controls on a single non-wrapping line.
#[must_use]
pub fn strip_nowrap(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    row(children).gap(t.rhythm().peer).align(Align::Center)
}

/// Controls of one group in a line, closer to each other than to anything else.
#[must_use]
pub fn cells(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    row(children).gap(t.rhythm().pair).align(Align::Stretch)
}

/// Lines of [`cells`] that make one block, as far apart as the cells in them.
#[must_use]
pub fn block_of(t: &Tokens, lines: impl IntoIterator<Item = El>) -> El {
    col(lines).gap(t.rhythm().pair).align(Align::Start)
}

/// Groups on a single line, set apart by the space between regions rather than between siblings.
#[must_use]
pub fn sections_in_line(t: &Tokens, groups: impl IntoIterator<Item = El>) -> El {
    row(groups).gap(t.rhythm().section).align(Align::Center)
}

/// A header, footer or tool bar: `start` and `end` controls at either side of one surface.
#[must_use]
pub fn bar(
    t: &Tokens,
    start: impl IntoIterator<Item = El>,
    end: impl IntoIterator<Item = El>,
) -> El {
    let r = t.rhythm();
    let body = row(start.into_iter().chain([spacer()]).chain(end))
        .gap(r.peer)
        .align(Align::Center);
    surface(t, Role::Group, body, r.peer)
}

/// A [`bar`] whose `middle` stays centred on the bar whatever stands at either side.
#[must_use]
pub fn bar_centered(t: &Tokens, start: El, middle: El, end: El) -> El {
    let r = t.rhythm();
    let side = |el: El, justify| row([el]).justify(justify).grow(1.0).basis(0.0);
    let body = row([side(start, Justify::Start), middle, side(end, Justify::End)])
        .gap(r.peer)
        .align(Align::Center);
    surface(t, Role::Group, body, r.pair).pad((r.group, r.pair))
}

/// A side panel of [`section`]s beside a flexible stage: it keeps its width while the stage flexes.
#[must_use]
pub fn inspector(t: &Tokens, sections: impl IntoIterator<Item = El>) -> El {
    let r = t.rhythm();
    let mut el = surface(t, Role::Group, col(sections).align(Align::Stretch), r.group);
    el.shrink = 0.0;
    el
}

/// Cards or modules side by side, wrapping onto new lines; the space between them is the page.
#[must_use]
pub fn rack(t: &Tokens, modules: impl IntoIterator<Item = El>) -> El {
    row(modules)
        .gap(t.rhythm().peer)
        .align(Align::Stretch)
        .wrap()
}

/// A floating surface for menus and popovers: the overlay plane and a shadow, no border.
#[must_use]
pub fn popover(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    let r = t.rhythm();
    let body = col(children).gap(r.pair).align(Align::Stretch);
    surface(t, Role::Floating, body, r.peer)
}

/// A [`popover`] that stays open over live content. At `live` 0 it is dim, and what is behind it
/// shows through blurred; at 1 it is solid. Ease `live` with the pointer.
#[must_use]
pub fn frosted(t: &Tokens, live: f32, children: impl IntoIterator<Item = El>) -> El {
    let live = live.clamp(0.0, 1.0);
    popover(t, children)
        .fill(t.tone(Tone::Overlay).with_alpha(0.7 + 0.3 * live))
        // Not `backdrop_blur`, which draws a glass highlight along the top.
        .backdrop_effect(morf::Effect::Blur { radius: t.space.l })
        .opacity(0.7 + 0.3 * live)
}

/// Pairs a module or card `header` with its `body` using `t.space.l` (12 px on an 8 px grid,
/// Spectrum 2 `spacing-200`) to enforce clear header-to-body relational proximity.
#[must_use]
pub fn header_body(t: &Tokens, header: El, body: El) -> El {
    col([header, body]).gap(t.space.l).align(Align::Stretch)
}

/// Pairs a label directly with its control using a snug `t.space.m` (8 px on an 8 px grid) gap,
/// avoiding full-width spacer chasms that weaken Gestalt proximity.
#[must_use]
pub fn field_row(t: &Tokens, label: impl Into<String>, control: El) -> El {
    row([
        ink_text(t, label, Type::Label, Face::Body, t.tone(Tone::Ink)).lines(1),
        control,
    ])
    .gap(t.space.m)
    .align(Align::Center)
    .min_h(t.size.control)
}

/// An aligned Settings or inspector row with a fixed-width label column and a snug `t.space.s`
/// (6 px on an 8 px grid) gap directly to its control, keeping paired labels and inputs coupled.
#[must_use]
pub fn form_pair(t: &Tokens, label: impl Into<String>, label_w: f32, control: El) -> El {
    row([
        ink_text(t, label, Type::Label, Face::Body, t.tone(Tone::Ink))
            .lines(1)
            .min_w(0.0)
            .w(label_w)
            .fixed(),
        control,
    ])
    .gap(t.space.s)
    .align(Align::Center)
    .min_h(t.size.control)
}
