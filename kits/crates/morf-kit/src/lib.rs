#![forbid(unsafe_code)]
//! `morf-kit`: the MORF 2 design system. [`Tokens`] hold every colour, size, radius, stroke and
//! motion by role; [`Value`] binds a control to what it edits and [`drive`] turns pointer and keys
//! into whole gestures; [`prim`] holds the building blocks the kit crates and design crates
//! compose. Only kit crates use [`paint`].

#[cfg(feature = "moose")]
mod bind;
pub mod dial;
pub mod paint;
pub mod prim;
pub mod scope;
pub mod testing;
pub mod tokens;
pub mod value;

#[cfg(feature = "moose")]
pub use bind::{Bind, Bound};
pub use dial::{Dial, DialStyle, dial};
pub use prim::{
    Icon, Label, Shape, Side, art, at, dot, glyph, icon, ink_text, label, named, panel, rule,
    swatch, vertical_label,
};
pub use scope::{PhaseScopeData, phase_scope};
pub use tokens::{
    Chrome, Face, Faces, Family, Ink, Motion, Palette, Radii, SERIES, SERIES_GAP, Sizes, Space,
    Strokes, SurfaceStyle, Tokens, Tone, Type, TypeScale, delta_e,
};
pub use value::{
    Axis, ModReach, ModSpan, Polarity, Ranged, Value, activated, commit, cycle, drive, flip, snap,
};

use morf::prelude::{El, IntoEl};

/// A component's element and whether its value changed this frame.
#[derive(Debug, Clone)]
pub struct Response {
    pub changed: bool,
    pub submitted: bool,
    pub el: El,
}

impl IntoEl for Response {
    fn into_el(self) -> El {
        self.el
    }
}

#[derive(Default)]
struct HoverSet {
    active: Vec<morf::Id>,
}

/// How hovered `id` is, eased over the tokens' hover time: 0 at rest, 1 under the pointer.
pub fn hover(ui: &mut morf::Ui, t: &Tokens, id: impl Into<morf::Id>) -> f32 {
    let id = id.into();
    let on = ui.hovered(id) || ui.active(id);
    if !on {
        let active = &ui.local::<HoverSet>(morf::Id::default()).active;
        if active.is_empty() || !active.contains(&id) {
            return 0.0;
        }
    } else {
        let active = &mut ui.local::<HoverSet>(morf::Id::default()).active;
        if !active.contains(&id) {
            active.push(id);
            let hid = id.join("hover");
            let _ = ui.tween_ease(hid, 0.0, 0.0, t.motion.ease);
            return ui.tween_ease(hid, 1.0, t.motion.hover_s, t.motion.ease);
        }
    }
    let v = ui.tween_ease(
        id.join("hover"),
        if on { 1.0 } else { 0.0 },
        t.motion.hover_s,
        t.motion.ease,
    );
    if !on && v == 0.0 {
        let active = &mut ui.local::<HoverSet>(morf::Id::default()).active;
        if let Some(i) = active.iter().position(|&x| x == id) {
            active.swap_remove(i);
        }
    }
    v
}
