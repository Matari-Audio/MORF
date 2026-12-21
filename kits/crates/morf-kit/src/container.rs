//! The canonical containers. Each owns its plane, padding and gaps, so a view states what belongs
//! together and never spells out a gap, a fill or a border.
//!
//! Planes are inherited: a [`card`] in a [`card`] steps up, a [`well`] in a [`well`] steps back, and
//! [`group`], [`strip`], [`rack`] and [`section`] paint nothing. Distances follow [`Rhythm`]
//! (4/8/16/24 on an 8 px grid): the closer two things are, the more they belong together.
//!
//! [`Rhythm`]: crate::Rhythm

use morf::dsl::Radius;
use morf::prelude::{Align, El, PlaneRole, col, row, spacer};

use crate::plane::{Role, Skin, concentric};
use crate::tokens::{RadiusRole, Tokens};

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
    crate::prim::section_group(t, title, "", body)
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
