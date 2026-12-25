//! Unified Design Plane: pure declarative surface resolution (`treat` -> `surface` -> `apply`)
//! and studio `Style` recipes (`Style::STUDIO`, `Style::GRAPHITE`, `Style::OBSIDIAN`).
//!
//! Focus rings render as blur-0 spread [`morf::dsl::ShadowSpec`]s so they NEVER overwrite `.stroke()`.

use morf::dsl::Elevation as DslElevation;
use morf::prelude::{Color, El, Fill, Role as Paint};
use morf::raw::CanvasKey;
use morf::theme::{Plane, ThemeSpec, wash};

use crate::paint::box_fade;
pub use crate::plane_core::{
    AccentFill, Edge, Elevation, Emphasis, MIN_NESTED_RADIUS, Rhythm, Ring, Role, Separation,
    State, Treatment, active_layers, concentric, treat,
};
use crate::tokens::{Family, Palette, Radii, RadiusRole, Tokens, Tone};
use morf::theme::contrast::wash_away;
pub use morf::theme::contrast::{AA_TEXT, NON_TEXT, contrast_ratio, ink_on, readable};

impl From<Elevation> for DslElevation {
    fn from(lift: Elevation) -> Self {
        match lift {
            Elevation::Flat => Self::Flat,
            Elevation::Raised => Self::Raised,
            Elevation::Floating => Self::Floating,
        }
    }
}

/// Concrete resolved surface tokens ready for [`apply`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surface {
    pub fill: Option<Color>,
    pub ramp: Option<Color>,
    pub edge: Option<(Color, f32)>,
    pub lift: Elevation,
    pub radius: f32,
    pub ink: Color,
    pub muted: Color,
    pub ring: Option<(Color, f32, Ring)>,
}

/// A studio family as data: one [`ThemeSpec`] for its colours plus its geometry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub family: Family,
    pub spec: ThemeSpec,
    pub accent_fill: AccentFill,
    pub radii: Radii,
    pub body_px: f32,
    pub space_unit: f32,
}

impl Style {
    const SQUARE: Radii = Radii {
        control: 0.0,
        panel: 0.0,
        pill: 0.0,
    };

    /// **Studio**: rounded neutral graphite, flat accents.
    pub const STUDIO: Self = Self {
        family: Family::Studio,
        spec: ThemeSpec::new(Color::oklch(0.28, 0.0, 0.0), Color::oklch(0.93, 0.0, 0.0)),
        accent_fill: AccentFill::Flat,
        radii: Radii {
            control: 4.0,
            panel: 12.0,
            pill: 999.0,
        },
        body_px: 13.0,
        space_unit: 8.0,
    };

    /// **Graphite**: strictly achromatic, square corners.
    pub const GRAPHITE: Self = Self {
        family: Family::Graphite,
        spec: ThemeSpec::new(Color::oklch(0.24, 0.0, 0.0), Color::oklch(0.84, 0.0, 0.0)),
        radii: Self::SQUARE,
        ..Self::STUDIO
    };

    /// **Obsidian**: nocturnal violet ground, square corners, gradient cyan accent.
    pub const OBSIDIAN: Self = Self {
        family: Family::Obsidian,
        spec: ThemeSpec::new(
            Color::oklch(0.22, 0.03, 282.0),
            Color::oklch(0.68, 0.15, 244.0),
        ),
        accent_fill: AccentFill::Ramp { tail: 0.14 },
        radii: Self::SQUARE,
        ..Self::STUDIO
    };

    /// The recipe of a built-in family.
    #[must_use]
    pub const fn of(family: Family) -> Self {
        match family {
            Family::Studio => Self::STUDIO,
            Family::Graphite => Self::GRAPHITE,
            Family::Obsidian => Self::OBSIDIAN,
        }
    }
}

/// Builds a complete [`Tokens`] bundle from a declarative [`Style`].
#[must_use]
pub fn tokens_from_style(style: &Style) -> Tokens {
    let mut t = Tokens::from_parts(
        style.family,
        &Palette::from_spec(&style.spec),
        style.body_px,
        style.space_unit,
        style.radii,
    );
    (t.chrome.gradient_accent, t.chrome.gradient_tail) = match style.accent_fill {
        AccentFill::Flat => (false, 0.0),
        AccentFill::Ramp { tail } => (true, tail),
    };
    t
}

/// A surface that takes its plane, accent and wash from where it is emitted: name what it is, not
/// what it sits on.
///
/// ```
/// use morf::prelude::row;
/// use morf_kit::{Emphasis, Skin, Tokens};
/// let t = Tokens::studio();
/// let button = Skin::control(Emphasis::Tonal).hover(0.4).apply(&t, row([]));
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
#[must_use]
pub struct Skin {
    role: Role,
    emphasis: Emphasis,
    state: State,
    wash: (f32, f32),
}

/// How much ink a neutral control lays over its ground: about one plane. Paint blends in linear
/// light, so on a dark ground a little goes a long way.
const NEUTRAL_STEP: f32 = 0.025;

impl Skin {
    pub const fn new(role: Role) -> Self {
        Self {
            role,
            emphasis: Emphasis::Tonal,
            state: State::NONE,
            wash: (0.0, 0.0),
        }
    }
    pub const fn control(emphasis: Emphasis) -> Self {
        Self {
            emphasis,
            ..Self::new(Role::Control)
        }
    }
    pub const fn state(mut self, state: State) -> Self {
        self.state = state;
        self
    }
    /// Eased hover factor from [`crate::hover`].
    pub const fn hover(mut self, hover: f32) -> Self {
        self.wash.0 = hover;
        self
    }
    /// Eased press factor from [`crate::press`].
    pub const fn press(mut self, press: f32) -> Self {
        self.wash.1 = press;
        self
    }

    /// The parent only decides the plane, which the emitter resolves; nothing else depends on it.
    fn treatment(&self, t: &Tokens) -> Treatment {
        let sep = if t.edged() {
            Separation::Edged
        } else {
            Separation::Tonal
        };
        treat(self.role, Plane::Page, self.emphasis, self.state, sep)
    }

    /// The colour role for this surface's text and icons.
    #[must_use]
    pub fn ink(&self, t: &Tokens) -> Paint {
        match self.treatment(t).ink {
            Tone::OnAccent => Paint::OnAccent,
            _ => Paint::Ink,
        }
    }

    /// Paints the surface on `el`.
    #[must_use]
    pub fn apply(self, t: &Tokens, el: El) -> El {
        let tr = self.treatment(t);
        let amount = if self.state.has(State::DISABLED) {
            0.0
        } else {
            wash(self.wash.0, self.wash.1)
        };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "wash() is within 0..=0.15"
        )]
        let n = (amount * 255.0).round() as u8;
        let mut el = el.radius(role_radius(t, self.role));
        if self.role == Role::Scrim {
            return el.fill(SCRIM);
        }
        if tr.opaque {
            el = el.plane(self.role.plane_role());
        }
        el = match tr.fill {
            Tone::Accent => el.fill(Paint::AccentWash(n)),
            _ if tr.opaque || n > 0 => el.fill(Paint::Wash(n)),
            _ => el,
        };
        if tr.edge == Edge::Control {
            el = el.stroke(Paint::Edge, t.stroke.hairline);
        }
        el = lifted(el, tr.lift);
        match tr.ring {
            Ring::None => el,
            _ if t.chrome.focus_width <= 0.0 => el,
            Ring::Outset if tr.opaque => {
                el.shadow(0.0, 0.0, 0.0, t.chrome.focus_width, Paint::Accent)
            }
            _ => el.inset_shadow(0.0, 0.0, 0.0, t.chrome.focus_width, Paint::Accent),
        }
    }
}

const SCRIM: Color = Color::oklcha(0.0, 0.0, 0.0, 0.32);

const fn role_radius(t: &Tokens, role: Role) -> f32 {
    match role {
        Role::Canvas | Role::Section | Role::Scrim => 0.0,
        Role::Group | Role::Inset => t.radius.role(RadiusRole::Container),
        Role::Control | Role::Field => t.radius.role(RadiusRole::Control),
        Role::Floating | Role::Modal => t.radius.role(RadiusRole::Floating),
    }
}

fn lifted(mut el: El, lift: Elevation) -> El {
    for sh in DslElevation::from(lift).shadows() {
        let ([x, y], color) = (sh.offset, sh.color.clone());
        el = if sh.inset {
            el.inset_shadow(x, y, sh.blur, sh.spread, color)
        } else {
            el.shadow(x, y, sh.blur, sh.spread, color)
        };
    }
    el
}

/// Resolves a concrete [`Surface`] from `t` and the surface law [`treat`], for painters that need
/// finished colours. `parent` names the surface underneath by role and stands for that role directly
/// on the page; prefer [`Skin`], which inherits the real plane.
///
/// `hover` and `press` are `0.0..=1.0` tween factors (`morf_kit::hover()`/`morf_kit::press()`
/// when animated, or `1.0` for static/reduced-motion); both are suppressed to `0.0` when
/// [`State::DISABLED`] is set.
#[must_use]
pub fn surface(
    t: &Tokens,
    role: Role,
    parent: Role,
    e: Emphasis,
    s: State,
    hover: f32,
    press: f32,
) -> Surface {
    surface_toned(t, role, parent, e, s, hover, press, None)
}

/// Resolves a recessed tonal input field [`Surface`] (`Role::Field` over `Role::Canvas`,
/// `Emphasis::Tonal`, zero press wash).
///
/// Every non-well parent (`Canvas`, `Group`, `Control`, `Floating`, `Modal`) enters `Plane::Well`
/// for `Role::Field`, so fill, ink, muted ink, radius, lift, and focus ring are invariant across
/// resting and raised parent planes.
#[must_use]
pub fn field(t: &Tokens, state: State, hover: f32) -> Surface {
    surface(
        t,
        Role::Field,
        Role::Canvas,
        Emphasis::Tonal,
        state,
        hover,
        0.0,
    )
}

/// Like [`surface`], with an optional semantic `tone_override` (e.g. `Tone::Danger` on a
/// destructive button or latched toggle) that flows through the exact same hover/press/ramp/ink
/// contrast math so fill, edge, and ink never diverge.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors plane::surface plus optional semantic tone override"
)]
pub fn surface_toned(
    t: &Tokens,
    role: Role,
    parent: Role,
    e: Emphasis,
    s: State,
    hover: f32,
    press: f32,
    tone_override: Option<Tone>,
) -> Surface {
    let sep = if t.edged() {
        Separation::Edged
    } else {
        Separation::Tonal
    };
    let on = parent.assumed_plane();
    let tr = treat(role, on, e, s, sep);
    let under = t.tone(Tone::of(on));
    let disabled = s.has(State::DISABLED);
    let amount = if disabled { 0.0 } else { wash(hover, press) };

    let tint = tone_override.filter(|&x| x != Tone::Accent);
    let accented = tr.fill == Tone::Accent;
    let (rest, rest_ink) = match tint {
        Some(tone) if accented => (t.tone(tone), ink_on(t.tone(tone))),
        Some(tone) if role == Role::Control && e == Emphasis::Tonal => {
            (t.tone(tr.fill).mix(t.tone(tone), 0.16), t.tone(tone))
        }
        _ if role == Role::Control && e == Emphasis::Outline && !accented => {
            (t.tone(tr.fill), t.tone(tone_override.unwrap_or(tr.ink)))
        }
        _ => (t.tone(tr.fill), t.tone(tr.ink)),
    };

    let body = t.tone(Tone::Ink);
    // A neutral control is a step above whatever it stands on, not a colour of its own.
    let step = tint == Some(Tone::Ink) && role == Role::Control && e == Emphasis::Tonal;
    let fill = if role == Role::Scrim {
        Some(SCRIM)
    } else if step {
        Some(body.with_alpha(NEUTRAL_STEP + amount))
    } else if accented {
        Some(wash_away(rest, rest_ink, amount))
    } else if tr.opaque {
        Some(rest.mix(body, amount))
    } else if amount > 0.0 {
        Some(body.with_alpha(amount))
    } else {
        None
    };
    let ramp = (accented && t.chrome.gradient_accent).then(|| {
        fill.unwrap_or(rest)
            .mix(t.tone(Tone::Well), t.chrome.gradient_tail.clamp(0.0, 1.0))
    });
    // What the label is really read against: the washed fill, or the parent showing through.
    let ground = match fill {
        Some(c) if tr.opaque && !step => c,
        Some(c) if role != Role::Scrim => under.mix(c.with_alpha(1.0), c.0.a),
        _ => under,
    };
    let grounds = [ground, ramp.unwrap_or(ground)];
    let legible = |c: Color| {
        if grounds.iter().all(|&g| contrast_ratio(c, g) >= AA_TEXT) {
            c
        } else {
            readable(c, &grounds, AA_TEXT)
        }
    };
    let (ink, muted) = if disabled {
        (
            rest_ink.with_alpha(0.38),
            t.tone(Tone::Dim).with_alpha(0.38),
        )
    } else if role == Role::Scrim {
        (body, t.tone(Tone::Dim))
    } else {
        (legible(rest_ink), legible(t.tone(Tone::Dim)))
    };

    let edge = (tr.edge == Edge::Control).then(|| {
        let mut c = tint.map_or(t.tone(Tone::Hairline), |tone| t.tone(tone));
        if contrast_ratio(c, under) < NON_TEXT {
            c = readable(under.mix(body, 0.5), &[under], NON_TEXT);
        }
        (c, t.stroke.hairline)
    });
    let radius = role_radius(t, role);
    let ring = match tr.ring {
        Ring::None => None,
        r @ (Ring::Inset | Ring::Outset) => {
            Some((t.tone(t.chrome.focus_ring), t.chrome.focus_width, r))
        }
    };

    Surface {
        fill,
        ramp,
        edge,
        lift: tr.lift,
        radius,
        ink,
        muted,
        ring,
    }
}

/// Mixes a resolved [`Surface`] into a [`CanvasKey`] so memoized controls stay exact without
/// manually mirroring every token read by [`surface`]. Destructured exhaustively so new
/// [`Surface`] fields cannot be silently omitted.
pub fn key(k: CanvasKey, s: &Surface) -> CanvasKey {
    let Surface {
        fill,
        ramp,
        edge,
        lift,
        radius,
        ink,
        muted,
        ring,
    } = *s;
    k.opt_color(fill)
        .opt_color(ramp)
        .opt_color(edge.map(|(c, _)| c))
        .f32(edge.map_or(0.0, |(_, w)| w))
        .u64(lift as u64)
        .f32(radius)
        .color(ink)
        .color(muted)
        .opt_color(ring.map(|(c, _, _)| c))
        .f32(ring.map_or(0.0, |(_, w, _)| w))
        .u64(ring.map_or(0, |(_, _, r)| r as u64))
}

/// `el` with a line of `width` just inside its edge. Unlike a stroke it moves nothing, is never
/// clipped by a scroll view and leaves the element's own border alone.
#[must_use]
pub fn rim(el: El, width: f32, color: impl Into<Fill>) -> El {
    if width <= 0.0 {
        return el;
    }
    el.inset_shadow(0.0, 0.0, 0.0, width, color)
}

/// `el` with the keyboard-focus line as its border while `on`, in place of any border it has.
#[must_use]
pub fn focus_line(t: &Tokens, el: El, on: bool) -> El {
    if on {
        el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width)
    } else {
        el
    }
}

/// Appends a blur-0 spread focus ring to `el` using `t`'s focus tokens without touching `.stroke()`.
///
/// **Invariant:** In `morf-gpu`, `El::shadow(0, 0, 0, spread, color)` (`inset: false`) paints a
/// solid rectangle across the entire interior with no cutout and relies on an opaque `.fill()` to
/// mask it. Callers on transparent or translucent elements **must** pass [`Ring::Inset`], which
/// renders a true hollow ring via `El::inset_shadow`.
#[must_use]
pub fn apply_ring(el: El, t: &Tokens, ring: Ring) -> El {
    let rw = t.chrome.focus_width;
    if rw <= 0.0 {
        return el;
    }
    let rc = t.tone(t.chrome.focus_ring);
    match ring {
        Ring::Outset => el.shadow(0.0, 0.0, 0.0, rw, rc),
        Ring::Inset => rim(el, rw, rc),
        Ring::None => el,
    }
}

/// Applies a resolved [`Surface`] to `el`. Appends elevation shadows and blur-0 focus rings via
/// `El::shadow`/`El::inset_shadow` so pre-existing caller shadows and `.stroke()` borders survive.
///
/// **Invariant:** `El::shadow` has no interior cutout, so whenever `s.fill` is `None` or
/// translucent (`alpha < 0.99`), or `s.ramp` is translucent (`alpha < 0.99`), a [`Ring::Outset`]
/// request is automatically emitted as [`Ring::Inset`] (`El::inset_shadow`) so resting
/// `Ghost`/`Outline` buttons and translucent surfaces never get a solid focus-color rectangle
/// painted behind their content.
#[must_use]
pub fn apply(mut el: El, s: &Surface) -> El {
    if s.radius > 0.0 {
        el = el.radius(s.radius);
    }
    match (s.fill, s.ramp) {
        (Some(head), Some(tail)) => el = el.fill(box_fade(90.0, tail, head)),
        (Some(c), None) => el = el.fill(c),
        (None, _) => {}
    }
    if let Some((c, w)) = s.edge
        && w > 0.0
    {
        el = el.stroke(c, w);
    }
    el = lifted(el, s.lift);
    if let Some((rc, rw, rk)) = s.ring
        && rw > 0.0
    {
        let opaque_fill =
            s.fill.is_some_and(|c| c.0.a >= 0.99) && s.ramp.is_none_or(|c| c.0.a >= 0.99);
        let effective = if rk == Ring::Outset && !opaque_fill {
            Ring::Inset
        } else {
            rk
        };
        match effective {
            Ring::Outset => el = el.shadow(0.0, 0.0, 0.0, rw, rc),
            Ring::Inset => el = rim(el, rw, rc),
            Ring::None => {}
        }
    }
    el
}
