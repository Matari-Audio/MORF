#![forbid(unsafe_code)]
//! `morf-kit`: the MORF 2 design system. [`Tokens`] hold every colour, size, radius, stroke and
//! motion by role, derived from one [`ThemeSpec`]; [`plane`] holds the surface law and [`container`]
//! the canonical containers; [`Value`] binds a control to what it edits and [`drive`] turns pointer
//! and keys into whole gestures; [`prim`] holds the building blocks the kit crates and design crates
//! compose. Only kit crates use [`paint`].

pub mod axis;
pub mod behavior;
#[cfg(feature = "moose")]
mod bind;
mod card;
pub mod container;
pub mod curve_hit;
mod drop_marks;
pub mod paint;
pub mod plane;
mod plane_core;
pub mod prim;
#[cfg(kani)]
mod proofs;
pub mod scalar;
pub mod scope;
pub mod snap;
mod symbol;
pub mod testing;
pub mod tokens;
pub mod value;
mod value_core;

pub use axis::{AxisScale, format_beats, format_samples, format_seconds};
#[cfg(feature = "moose")]
pub use bind::{Bind, Bound};
pub use card::{CardBuilder, CardResponse, Inverted, card, power_button};
pub use curve_hit::{CurveHit, closest_on_segment};
pub use drop_marks::{drop_zone, insertion_bar};
pub use plane::{
    AccentFill, Edge, Elevation, Emphasis, Rhythm, Ring, Role, Separation, Skin, State, Style,
    Surface, Treatment, active_layers, apply as apply_surface, apply_ring, concentric,
    contrast_ratio, focus_line, rim, surface as resolve_surface, surface_toned, tokens_from_style,
    treat,
};
pub use prim::{
    ArtCap, ArtGradient, ArtJoin, ArtPaint, ArtStop, ArtStroke, Icon, Label, Shape, Side,
    Transform2D, art, at, dot, glyph, icon, ink_text, label, named, plate, rule, spectral_seam,
    swatch, vertical_label, vertical_label_centered,
};
pub use scalar::{ScalarValue, Taper};
pub use scope::{PhaseScopeData, phase_scope};
pub use snap::{
    DEFAULT_CAPTURE_RADIUS, MAX_COARSE_TICKS, SnapGrid, SnapMode, SnapOutcome, SnapSpec,
    coarse_ticks, snap_norm,
};
pub use symbol::{Mark, Symbol, symbol};
pub use tokens::{
    Chrome, ElevationViolation, Face, Faces, Family, Ink, MAX_ELEVATION_STEP, MIN_ELEVATION_STEP,
    Motion, Palette, Radii, RadiusRole, SERIES, SERIES_GAP, Sizes, Space, Strokes, SurfaceStyle,
    Tokens, Tone, Type, TypeScale, delta_e,
};
pub use value::{
    BindingKey, BoolValue, ModReach, ModSpan, Polarity, Ranged, Switch, Value, Values, activated,
    commit, cycle, drive, flip, snap,
};
pub use value_core::AnimSet;

pub use morf::Axis;
pub use morf::theme::{AccentScope, Plane, PlaneRole, ThemeSpec};

use morf::prelude::{El, IntoEl};

/// A component's element and whether its value changed this frame.
#[derive(Debug, Clone)]
pub struct Response {
    pub changed: bool,
    pub submitted: bool,
    pub el: El,
}

/// Opaque token claiming exclusive ownership of a single OS clipboard write queued on a [`morf::Ui`].
///
/// Backed directly by `Ui::set_clipboard_tracked`, `Ui::clipboard_write_seq`, and
/// `Ui::take_clipboard_write_result_for`, so even a direct `ui.set_clipboard(...)` call from a
/// plugin view supersedes any earlier pending cut or copy confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardWriteToken(u64);

/// Outcome of polling an owned clipboard write via [`take_clipboard_write_result_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardWriteStatus {
    /// This token is still the active writer and the host has not acknowledged it yet.
    Pending,
    /// A newer clipboard write superseded this token before its acknowledgement arrived.
    Superseded,
    /// The host acknowledged this exact write (`true` = succeeded, `false` = failed).
    Completed(bool),
}

/// Queues `text` for the OS clipboard on `ui` and returns a unique [`ClipboardWriteToken`]
/// claiming exclusive ownership of the resulting write acknowledgement.
pub fn write_clipboard(ui: &mut morf::Ui, text: impl Into<String>) -> ClipboardWriteToken {
    ClipboardWriteToken(ui.set_clipboard_tracked(text))
}

/// Polls the write acknowledgement for `token` on `ui` without stealing another writer's result.
pub fn take_clipboard_write_result_for(
    ui: &mut morf::Ui,
    token: ClipboardWriteToken,
) -> ClipboardWriteStatus {
    if token.0 == 0 || ui.clipboard_write_seq() != token.0 {
        return ClipboardWriteStatus::Superseded;
    }
    match ui.take_clipboard_write_result_for(token.0) {
        Some(succeeded) => ClipboardWriteStatus::Completed(succeeded),
        None => ClipboardWriteStatus::Pending,
    }
}

impl IntoEl for Response {
    fn into_el(self) -> El {
        self.el
    }
}

#[derive(Default)]
struct HoverAnim(AnimSet<morf::Id, (), 64>);

#[derive(Default)]
struct PressAnim(AnimSet<morf::Id, (), 64>);

fn anim_channel<T: Default + 'static>(
    ui: &mut morf::Ui,
    t: &Tokens,
    id: morf::Id,
    tag: &'static str,
    on: bool,
    dur: f32,
    get: fn(&mut T) -> &mut AnimSet<morf::Id, (), 64>,
) -> f32 {
    if !on {
        let set = get(ui.local::<T>(morf::Id::default()));
        if set.is_empty() || !set.contains(id) {
            return 0.0;
        }
    } else {
        let set = get(ui.local::<T>(morf::Id::default()));
        if !set.contains(id) {
            set.insert(id, ());
            let aid = id.join(tag);
            let _ = ui.tween_ease(aid, 0.0, 0.0, t.motion.ease);
            return ui.tween_ease(aid, 1.0, dur, t.motion.ease);
        }
    }
    let v = ui.tween_ease(id.join(tag), if on { 1.0 } else { 0.0 }, dur, t.motion.ease);
    if !on && v == 0.0 {
        let _ = get(ui.local::<T>(morf::Id::default())).remove(id);
    }
    v
}

/// How hovered `id` is, eased over the tokens' hover time: 0 at rest, 1 under the pointer.
pub fn hover(ui: &mut morf::Ui, t: &Tokens, id: impl Into<morf::Id>) -> f32 {
    behavior::prune_orphans(ui);
    let id = id.into();
    let on = ui.hovered(id) || ui.active(id);
    anim_channel::<HoverAnim>(ui, t, id, "hover", on, t.motion.hover_s, |a| &mut a.0)
}

const MAX_PART_ID_CACHE: usize = 1024;

thread_local! {
    static PART_IDS: std::cell::RefCell<std::collections::HashMap<(morf::Id, usize), morf::Id>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Zero-alloc-on-hit interned `"{base}:{index}"` id (bounded cache), preserving exact
/// string IDs for segmented cells, select options, and menu items.
#[must_use]
pub fn part_id(base: morf::Id, index: usize) -> morf::Id {
    PART_IDS.with(|cache| {
        if let Some(&id) = cache.borrow().get(&(base, index)) {
            return id;
        }
        let id = morf::Id::of(&format!("{}:{index}", base.as_str()));
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_PART_ID_CACHE {
            map.clear();
        }
        map.insert((base, index), id);
        id
    })
}

/// How actively pressed `id` is, eased over `(t.motion.hover_s * 0.55).max(0.04)`: 0 at rest, 1
/// while held. Tracked in a separate [`AnimSet`] so an untouched idle editor requests 0 Hz frames.
pub fn press(ui: &mut morf::Ui, t: &Tokens, id: impl Into<morf::Id>) -> f32 {
    behavior::prune_orphans(ui);
    let id = id.into();
    let on = ui.active(id);
    let dur = (t.motion.hover_s * 0.55).max(0.04);
    anim_channel::<PressAnim>(ui, t, id, "press", on, dur, |a| &mut a.0)
}
