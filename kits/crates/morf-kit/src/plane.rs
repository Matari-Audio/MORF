//! Unified Design Plane: pure declarative surface resolution (`treat` -> `surface` -> `apply`)
//! and studio `Style` recipes (`Style::STUDIO`, `Style::GRAPHITE`, `Style::OBSIDIAN`).
//!
//! Focus rings render as blur-0 spread [`ShadowSpec`]s so they NEVER overwrite `.stroke()`.

use morf::dsl::Elevation as DslElevation;
use morf::prelude::{CanvasKey, Color, El};

use crate::paint::box_fade;
pub use crate::plane_core::{
    AccentFill, Edge, Elevation, Emphasis, Rhythm, Ring, Role, Separation, State, Treatment,
    active_layers, concentric, treat,
};
use crate::tokens::{BorderPolicy, Family, Palette, Radii, RadiusRole, Tokens, Tone, delta_e};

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

/// Declarative studio style recipe (`Style::STUDIO`, `Style::GRAPHITE`, `Style::OBSIDIAN`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub family: Family,
    pub separation: Separation,
    pub accent_fill: AccentFill,
    pub dark: bool,
    pub radii: Radii,
    pub body_px: f32,
    pub space_unit: f32,
    pub palette: Palette,
}

impl Style {
    /// **Studio**: rounded neutral graphite, tonal separation, flat accents.
    pub const STUDIO: Self = Self {
        family: Family::Studio,
        separation: Separation::Tonal,
        accent_fill: AccentFill::Flat,
        dark: true,
        radii: Radii {
            control: 5.0,
            panel: 12.0,
            pill: 999.0,
        },
        body_px: 13.0,
        space_unit: 8.0,
        palette: Palette {
            canvas: Color::oklch(0.34, 0.0, 0.0),
            surface: Color::oklch(0.39, 0.0, 0.0),
            raised: Color::oklch(0.48, 0.0, 0.0),
            field: Color::oklch(0.43, 0.0, 0.0),
            well: Color::oklch(0.26, 0.0, 0.0),
            ink: Color::oklch(0.94, 0.0, 0.0),
            dim: Color::oklch(0.72, 0.0, 0.0),
            accent: Color::oklch(0.93, 0.0, 0.0),
            on_accent: Color::oklch(0.29, 0.0, 0.0),
            success: Color::oklch(0.66, 0.09, 173.0),
            warning: Color::oklch(0.73, 0.10, 232.0),
            danger: Color::oklch(0.70, 0.15, 6.0),
            hairline: Color::oklch(0.47, 0.0, 0.0),
        },
    };

    /// **Graphite**: strictly achromatic 0px-radius studio chrome with quiet structural hairlines.
    pub const GRAPHITE: Self = Self {
        family: Family::Graphite,
        separation: Separation::Hairline,
        accent_fill: AccentFill::Flat,
        dark: true,
        radii: Radii {
            control: 0.0,
            panel: 0.0,
            pill: 0.0,
        },
        body_px: 13.0,
        space_unit: 8.0,
        palette: Palette {
            canvas: Color::oklch(0.22, 0.0, 0.0),
            surface: Color::oklch(0.26, 0.0, 0.0),
            raised: Color::oklch(0.31, 0.0, 0.0),
            field: Color::oklch(0.16, 0.0, 0.0),
            well: Color::oklch(0.14, 0.0, 0.0),
            ink: Color::oklch(0.93, 0.0, 0.0),
            dim: Color::oklch(0.72, 0.0, 0.0),
            accent: Color::oklch(0.84, 0.0, 0.0),
            on_accent: Color::oklch(0.14, 0.0, 0.0),
            success: Color::oklch(0.72, 0.14, 145.0),
            warning: Color::oklch(0.75, 0.15, 105.0),
            danger: Color::oklch(0.62, 0.20, 25.0),
            hairline: Color::oklcha(0.93, 0.0, 0.0, 0.14),
        },
    };

    /// **Obsidian**: nocturnal 0px-radius architectural chrome with gradient cyan accent ramps.
    pub const OBSIDIAN: Self = Self {
        family: Family::Obsidian,
        separation: Separation::Hairline,
        accent_fill: AccentFill::Ramp { tail: 0.14 },
        dark: true,
        radii: Radii {
            control: 0.0,
            panel: 0.0,
            pill: 0.0,
        },
        body_px: 13.0,
        space_unit: 8.0,
        palette: Palette {
            canvas: Color::oklch(0.19, 0.03, 282.0),
            surface: Color::oklch(0.22, 0.04, 282.0),
            raised: Color::oklch(0.36, 0.03, 282.0),
            field: Color::oklch(0.17, 0.03, 282.0),
            well: Color::oklch(0.14, 0.03, 282.0),
            ink: Color::oklch(0.95, 0.01, 270.0),
            dim: Color::oklch(0.65, 0.03, 278.0),
            accent: Color::oklch(0.68, 0.15, 244.0),
            on_accent: Color::oklch(0.18, 0.02, 260.0),
            success: Color::oklch(0.78, 0.14, 162.0),
            warning: Color::oklch(0.86, 0.12, 101.0),
            danger: Color::oklch(0.65, 0.19, 15.0),
            hairline: Color::oklch(0.31, 0.04, 282.0),
        },
    };
}

/// Builds a complete [`Tokens`] bundle from a declarative [`Style`].
#[must_use]
pub fn tokens_from_style(style: &Style) -> Tokens {
    let mut t = Tokens::for_family(style.family);
    t.color = style.palette;
    t.text = crate::tokens::TypeScale::around(style.body_px);
    t.space = crate::tokens::Space::on(style.space_unit);
    t.radius = style.radii;
    t.size = crate::tokens::Sizes::derive(&t.text, &t.space);
    t.chrome = crate::tokens::Chrome::for_family(style.family, style.radii, t.stroke);
    match style.accent_fill {
        AccentFill::Flat => {
            t.chrome.gradient_accent = false;
            t.chrome.gradient_tail = 0.0;
        }
        AccentFill::Ramp { tail } => {
            t.chrome.gradient_accent = true;
            t.chrome.gradient_tail = tail;
        }
    }
    t
}

/// WCAG 2.1 relative luminance contrast ratio (`1.0..=21.0`) of `fg` alpha-composited over `bg`
/// in linear sRGB space.
#[must_use]
pub fn contrast_ratio(fg: Color, bg: Color) -> f32 {
    let f = fg.to_linear_rgba();
    let b = bg.to_linear_rgba();
    let a = if f.a.is_finite() {
        f.a.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let (br, bg_g, bb) = (
        b.r.clamp(0.0, 1.0),
        b.g.clamp(0.0, 1.0),
        b.b.clamp(0.0, 1.0),
    );
    let cr = (f.r.clamp(0.0, 1.0) * a + br * (1.0 - a)).clamp(0.0, 1.0);
    let cg = (f.g.clamp(0.0, 1.0) * a + bg_g * (1.0 - a)).clamp(0.0, 1.0);
    let cb = (f.b.clamp(0.0, 1.0) * a + bb * (1.0 - a)).clamp(0.0, 1.0);
    let l1 = (0.2126 * cr + 0.7152 * cg + 0.0722 * cb).clamp(0.0, 1.0);
    let l2 = (0.2126 * br + 0.7152 * bg_g + 0.0722 * bb).clamp(0.0, 1.0);
    let (hi, lo) = (l1.max(l2), l1.min(l2));
    (hi + 0.05) / (lo + 0.05)
}

/// Resolves a concrete [`Surface`] from `t` and the Unified Design Plane policy [`treat`].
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
    let dark = t.color.canvas.0.l < 0.5;
    let sep = match t.chrome.border_policy() {
        BorderPolicy::Hairline => Separation::Hairline,
        BorderPolicy::Layer | BorderPolicy::Minimal => Separation::Tonal,
    };
    let tonal_gap = delta_e(t.tone(Tone::Surface), t.tone(Tone::Canvas)) >= 0.03;
    let fill_clears_3_1 = contrast_ratio(t.tone(Tone::Field), t.tone(Tone::Surface)) >= 3.0;
    let tr = treat(role, parent, e, s, sep, dark, tonal_gap, fill_clears_3_1);

    let disabled = s.has(State::DISABLED);
    let h = if disabled || !hover.is_finite() {
        0.0
    } else {
        hover.clamp(0.0, 1.0)
    };
    let p = if disabled || !press.is_finite() {
        0.0
    } else {
        press.clamp(0.0, 1.0)
    };

    let custom_tone = tone_override.filter(|&x| x != Tone::Accent);
    let filled_accent = tr.fill == Tone::Accent;
    let (base_fill, base_ink) = if filled_accent && let Some(tone) = custom_tone {
        let f = t.tone(tone);
        let on_acc = t.tone(Tone::OnAccent);
        let body_ink = t.tone(Tone::Ink);
        let best = if contrast_ratio(on_acc, f) >= contrast_ratio(body_ink, f) {
            on_acc
        } else {
            body_ink
        };
        (f, best)
    } else if !filled_accent
        && matches!(role, Role::Control)
        && matches!(e, Emphasis::Tonal)
        && let Some(tone) = custom_tone
    {
        let tint = t.tone(tr.fill).mix(t.tone(tone), 0.16);
        let tc = t.tone(tone);
        let best = if contrast_ratio(tc, tint) >= 4.5 {
            tc
        } else {
            t.tone(tr.ink)
        };
        (tint, best)
    } else if matches!(role, Role::Control)
        && matches!(e, Emphasis::Outline)
        && !s.has(State::SELECTED)
        && let Some(tone) = tone_override
    {
        (t.tone(tr.fill), t.tone(tone))
    } else {
        (t.tone(tr.fill), t.tone(tr.ink))
    };

    let fill = if role == Role::Scrim {
        Some(Color::oklcha(0.0, 0.0, 0.0, 0.32))
    } else if tr.opaque {
        let mut c = base_fill;
        if h > 0.0 {
            c = c.mix(base_ink, h * 0.08);
        }
        if p > 0.0 {
            c = c.mix(base_ink, p * 0.14);
        }
        Some(c)
    } else if h > 0.0 || p > 0.0 {
        Some(
            t.tone(Tone::Ink)
                .with_alpha((h * 0.08 + p * 0.14).min(0.24)),
        )
    } else {
        None
    };

    let ramp = if filled_accent && t.chrome.gradient_accent {
        let head = fill.unwrap_or(base_fill);
        Some(head.mix(t.tone(Tone::Well), t.chrome.gradient_tail.clamp(0.0, 1.0)))
    } else {
        None
    };

    let edge = match tr.edge {
        Edge::None => None,
        Edge::Hairline => Some((t.tone(Tone::Hairline), t.stroke.hairline)),
        Edge::Control => {
            if matches!(role, Role::Control)
                && matches!(e, Emphasis::Outline)
                && !s.has(State::SELECTED)
                && let Some(tone) = custom_tone
            {
                Some((t.tone(tone), t.stroke.hairline))
            } else {
                let base = t.tone(Tone::Hairline);
                let bg = t.tone(Tone::Surface);
                let ink = t.tone(Tone::Ink);
                let mut c = base;
                for step in [0.45_f32, 0.65, 0.85, 1.0] {
                    if contrast_ratio(c, bg) >= 3.0 {
                        break;
                    }
                    c = base.mix(ink, step);
                }
                Some((c, t.stroke.hairline))
            }
        }
    };

    let radius = match role {
        Role::Canvas | Role::Section | Role::Scrim => 0.0,
        Role::Group | Role::Inset => t.radius.role(RadiusRole::Container),
        Role::Control | Role::Field => t.radius.role(RadiusRole::Control),
        Role::Floating | Role::Modal => t.radius.role(RadiusRole::Floating),
    };

    let (ink, muted) = if disabled {
        (
            base_ink.with_alpha(0.38),
            t.tone(Tone::Dim).with_alpha(0.38),
        )
    } else {
        (base_ink, t.tone(Tone::Dim))
    };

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
        Ring::Inset => el.inset_shadow(0.0, 0.0, 0.0, rw, rc),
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
    for sh in DslElevation::from(s.lift).shadows() {
        el = if sh.inset {
            el.inset_shadow(
                sh.offset[0],
                sh.offset[1],
                sh.blur,
                sh.spread,
                sh.color.clone(),
            )
        } else {
            el.shadow(
                sh.offset[0],
                sh.offset[1],
                sh.blur,
                sh.spread,
                sh.color.clone(),
            )
        };
    }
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
            Ring::Inset => el = el.inset_shadow(0.0, 0.0, 0.0, rw, rc),
            Ring::None => {}
        }
    }
    el
}
