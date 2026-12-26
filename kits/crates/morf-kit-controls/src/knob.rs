//! A rotary knob: a 270° track, unipolar or bipolar value arc, optional modulation arc, solid cap
//! or hollow donut body, and optional pointer. Every length is a share of the
//! face radius, so one style fits every knob size.

use std::borrow::Cow;

use morf::Id;
use morf::geometry::Point;
use morf::prelude::{A11y, Align, Color, Cursor, El, IntoEl, Len, Pin, XS, col, row};
use morf::raw::{CanvasKey, Draw, Focus as _, Join, MemoToken, Path, canvas_keyed};
use morf_kit::behavior::{Cx, DragValue};
use morf_kit::paint::{
    conic_sweep, conic_sweep_padded, disc, linear_stops, on_sweep, radial_stops, solid, stroke,
    sweep,
};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{Face, Family, ModReach, ModSpan, Polarity, Tokens, Tone, Type, Value, ink_text};

/// How a [`Knob`] or [`KnobFace`] maps its normalized value onto the 270° progress ring.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum KnobArc {
    /// Standard single-span progress arc driven by [`Polarity::span`].
    #[default]
    Standard,
    /// Symmetric 3-zone center-vs-outer-wings split arc with two radial dividers at `0.25`
    /// (10 o'clock) and `0.75` (2 o'clock) and no rotating pointer.
    Split,
}

/// Normalized `(lo, hi)` spans on the 270° sweep `[0.0, 1.0]` for [`KnobArc::Split`].
///
/// - `1.0`: `[Some((0.25, 0.75)), None]` (top center zone only; outer wings empty).
/// - `0.75`: `[Some((0.125, 0.875)), None]` (full center plus half of each outer wing).
/// - `0.5`: `[Some((0.0, 1.0)), None]` (full 270° ring, cut by dividers at `0.25` and `0.75`).
/// - `0.25`: `[Some((0.0, 0.375)), Some((0.625, 1.0))]` (outer wings plus half center split at top).
/// - `0.0`: `[Some((0.0, 0.25)), Some((0.75, 1.0))]` (both outer wings only; center empty).
///
/// Non-finite inputs fall back to `0.5`.
#[must_use]
pub fn split_spans(norm: f32) -> [Option<(f32, f32)>; 2] {
    let n = if norm.is_finite() {
        norm.clamp(0.0, 1.0)
    } else {
        0.5
    };
    if n >= 0.5 {
        let side_fill = (2.0 * (1.0 - n)).clamp(0.0, 1.0);
        let lo = 0.25 * (1.0 - side_fill);
        let hi = 0.75 + 0.25 * side_fill;
        [Some((lo, hi)), None]
    } else {
        let mid_half = 0.25 * (2.0 * n).clamp(0.0, 1.0);
        [Some((0.0, 0.25 + mid_half)), Some((0.75 - mid_half, 1.0))]
    }
}

/// Floating hover/drag value pill placement for a [`Knob`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum KnobValuePill {
    /// No floating value pill (default; zero change for existing callers).
    #[default]
    Off,
    /// Floating pill pinned centered above the knob (`PinEdge::Top`).
    Above,
    /// Floating pill pinned centered below the knob (`PinEdge::Bottom`).
    Below,
}

/// Where a [`Knob`] places its label and live value readout relative to the dial face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum KnobCaptions {
    /// Label below the dial, value readout beneath the label (classic default).
    #[default]
    Below,
    /// Value readout immediately below the dial, label beneath the readout (machined default).
    BelowReadoutTop,
    /// Label left and value readout right in a single row below the dial.
    Split,
    /// Label stacked over value readout to the right of the dial.
    InlineRight,
    /// Value readout only, placed inline to the right of the dial.
    InlineValueOnly,
    /// Dial face only; hides both label and value readout.
    None,
}

/// Centered procedural vector icon for hollow icon-ring dials ([`KnobStyle::hollow_ring`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DialGlyph {
    Phase,
    Click,
    Length,
    Gain,
    Tilt,
}

/// A knob's value mark: a radial line from `from` to `to` (shares of the radius) `width` wide, and
/// a dot of radius `dot` at `to`. `tone: None` paints it in the arc's tone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointer {
    pub from: f32,
    pub to: f32,
    pub width: f32,
    pub dot: f32,
    pub tone: Option<Tone>,
}

/// The central body of a knob.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KnobBody {
    /// Filled circular cap disc inset from the outer track by `KnobStyle::inset`.
    Solid,
    /// Flat circular face enclosed by a thin subtle perimeter outline ring (`Graphite`): `rim` is
    /// the outline stroke width as a share of radius (floored at `Tokens::stroke.hairline`).
    Outline { rim: f32 },
    /// Elevated circular matte cap (`Studio`) casting a soft downward drop shadow onto the
    /// thick wedge progress arc behind it (`shadow` = shadow reach as a share of radius).
    Floating { shadow: f32 },
    /// Hollow architectural donut ring (`Obsidian`): stroked at `ring` with stroke
    /// `width` (shares of the radius), leaving the center hole unobstructed so the background shows.
    Donut { ring: f32, width: f32 },
    /// Solid matte machined cylinder cap with tight moat contact shadow, subtle vertical
    /// depth sheen, inner top-rim chamfer bevel, dark outer perimeter rim, and a bold
    /// rim-inset rounded pointer groove.
    Machined,
    /// Translucent floating hollow icon-ring dial with soft touch halo, inner well, and arc bloom.
    Hollow,
}

/// How a [`knob`] is painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnobStyle {
    /// The outer track's centreline at rest, as a share of the face radius.
    pub ring: f32,
    /// The outer arc's stroke width at rest.
    pub width: f32,
    /// The outer arc's stroke width when hovered (expands outward from the inner edge).
    pub hover_width: f32,
    /// The gap between the track's inner edge and a solid/floating face disc.
    pub inset: f32,
    /// Round stroke caps (`true`) vs crisp radial square butt cuts (`false`).
    pub round: bool,
    /// Central cap geometry (flat disc, shadowed floating cap, machined cylinder, or hollow donut ring).
    pub body: KnobBody,
    /// Paint the active arc with a conical gradient fading from dim tail to bright head.
    pub gradient: bool,
    pub track: Tone,
    pub arc: Tone,
    pub face: Option<Tone>,
    pub pointer: Option<Pointer>,
    /// Name and value text under the face.
    pub captions: bool,
    /// Places the muted monospace value readout above the crisp label beneath the face
    /// (`false` = label above readout; `true` = readout above label).
    pub readout_above: bool,
    /// Soft drop shadow (down, slightly right) cast by a [`KnobBody::Donut`] cap, as its reach in
    /// shares of the radius. `0.0` casts none.
    pub cap_shadow: f32,
    /// Modulation drawn as a thin hairline lane this far (share of the radius) outside the active
    /// arc's outer edge, instead of over the arc. `0.0` paints modulation on the arc.
    pub mod_lane: f32,
}

impl KnobStyle {
    /// **Studio** knob: thick square-cut wedge progress arc (`0.78..0.92 R`)
    /// growing outward on hover (`0.78..1.00 R`), floating radially-lit matte cap casting a soft
    /// drop shadow onto the progress arc, and no pointer stick.
    #[must_use]
    pub const fn studio() -> Self {
        Self {
            ring: 0.85,
            width: 0.14,
            hover_width: 0.22,
            inset: 0.005,
            round: false,
            body: KnobBody::Floating { shadow: 0.11 },
            gradient: false,
            track: Tone::Well,
            arc: Tone::Accent,
            face: Some(Tone::Raised),
            pointer: None,
            captions: true,
            readout_above: false,
            cap_shadow: 0.0,
            mod_lane: 0.0,
        }
    }

    /// **Flat** knob: clean anti-skeuomorphic solid matte cap (`Tone::Dim`, lighter than all dark
    /// surface planes) with zero drop shadow, zero metallic sheen or gradient, zero recessed moat,
    /// and zero inner chamfer bevels; crisp flat-butt 270° outer value ring (`0.80..0.94 R`,
    /// expanding outward to `1.00 R` on hover) on a cohesive lifted rail between the dark panel
    /// background and matte cap, with a solid dark/contrast radial indicator line (`Tone::Well`).
    #[must_use]
    pub const fn flat() -> Self {
        Self {
            ring: 0.87,
            width: 0.14,
            hover_width: 0.20,
            inset: 0.03,
            round: false,
            body: KnobBody::Solid,
            gradient: false,
            track: Tone::Well,
            arc: Tone::Accent,
            face: Some(Tone::Dim),
            pointer: Some(Pointer {
                from: 0.20,
                to: 0.69,
                width: 0.095,
                dot: 0.0,
                tone: Some(Tone::Well),
            }),
            captions: true,
            readout_above: true,
            cap_shadow: 0.0,
            mod_lane: 0.0,
        }
    }

    /// **Machined** knob: thick flat-butt 270° outer value ring (`0.76..0.97 R`, expanding
    /// outward to `1.00 R` on hover), tight recessed moat (`0.09 R`), fuller 5-layer matte
    /// machined cap (`0.67 R`) with radial contact shadow, vertical depth sheen, inner chamfer
    /// bevel, dark outer perimeter rim, bold rim-inset rounded pointer groove, and monospace
    /// readout stacked above the bright label.
    #[must_use]
    pub const fn machined() -> Self {
        Self {
            ring: 0.865,
            width: 0.21,
            hover_width: 0.24,
            inset: 0.09,
            round: false,
            body: KnobBody::Machined,
            gradient: false,
            track: Tone::Well,
            arc: Tone::Accent,
            face: Some(Tone::Raised),
            pointer: None,
            captions: true,
            readout_above: true,
            cap_shadow: 0.0,
            mod_lane: 0.0,
        }
    }

    /// **Graphite** knob: thin outline circle enclosing a flat dark graphite face, crisp
    /// radial ink pointer line, and subtle outer 270° value arc (`0.86..0.94 R`) thickening
    /// outward on hover (`0.86..1.00 R`), zero gradients.
    #[must_use]
    pub const fn graphite() -> Self {
        Self {
            ring: 0.90,
            width: 0.08,
            hover_width: 0.15,
            inset: 0.04,
            round: false,
            body: KnobBody::Outline { rim: 0.045 },
            track: Tone::Well,
            face: Some(Tone::Surface),
            pointer: Some(Pointer {
                from: 0.14,
                to: 0.76,
                width: 0.062,
                dot: 0.0,
                tone: Some(Tone::Ink),
            }),
            ..Self::studio()
        }
    }

    /// **Obsidian** knob: hollow inner donut ring (`0.37..0.63 R`, one tone lighter than `Raised`)
    /// with unobstructed canvas center and an accent pointer across it, an outer conic-gradient
    /// arc (`0.63..0.87 R`) touching the donut and thickening outward to `0.94 R` on hover, a soft
    /// cap shadow, and modulation as a hairline lane outside the arc.
    #[must_use]
    pub const fn obsidian() -> Self {
        Self {
            // Inner edge `0.63 R` meets the donut's outer edge: no dark gap.
            ring: 0.75,
            width: 0.24,
            hover_width: 0.31,
            inset: 0.0,
            round: false,
            body: KnobBody::Donut {
                ring: 0.50,
                width: 0.26,
            },
            gradient: true,
            track: Tone::Well,
            face: Some(Tone::Overlay),
            pointer: Some(Pointer {
                from: 0.37,
                to: 0.63,
                width: 0.09,
                dot: 0.0,
                tone: None,
            }),
            cap_shadow: 0.12,
            mod_lane: 0.05,
            ..Self::studio()
        }
    }

    /// Derives a knob style directly from orthogonal token properties (corner radius, gradient
    /// accent, and border policy) rather than matching a family enum.
    #[must_use]
    pub const fn from_tokens(t: &Tokens) -> Self {
        let round = t.radius.control > 0.0;
        if t.chrome.gradient_accent {
            Self::obsidian()
        } else if !round {
            Self::graphite()
        } else {
            Self::studio()
        }
    }

    /// The canonical knob style for `family`.
    #[must_use]
    pub const fn for_family(family: Family) -> Self {
        match family {
            Family::Studio => Self::studio(),
            Family::Graphite => Self::graphite(),
            Family::Obsidian => Self::obsidian(),
        }
    }

    /// Compatibility alias for pre-v2 plugins; prefer [`Self::graphite`] or [`Self::for_family`].
    #[must_use]
    pub const fn clean() -> Self {
        Self::graphite()
    }

    /// **Hollow Ring** dial: sleek floating round-capped 270° smoked track, high-contrast
    /// conic-gradient active sweep, and unobstructed hollow center for [`DialGlyph`].
    #[must_use]
    pub const fn hollow_ring() -> Self {
        Self {
            ring: 0.85,
            width: 0.125,
            hover_width: 0.148,
            inset: 0.0,
            round: true,
            body: KnobBody::Hollow,
            gradient: true,
            track: Tone::Ink,
            arc: Tone::Accent,
            face: None,
            pointer: None,
            captions: false,
            readout_above: false,
            cap_shadow: 0.0,
            mod_lane: 0.0,
        }
    }

    /// Mixes the face's geometry into `k`. Every field is named so a new one must be keyed before
    /// this compiles; tones are keyed as resolved colours, and captions are not drawn by the face.
    fn key(self, k: CanvasKey) -> CanvasKey {
        let Self {
            ring,
            width,
            hover_width,
            inset,
            round,
            body,
            gradient,
            track: _,
            arc: _,
            face: _,
            pointer,
            captions: _,
            readout_above: _,
            cap_shadow,
            mod_lane,
        } = self;
        let k = k
            .f32(ring)
            .f32(width)
            .f32(hover_width)
            .f32(inset)
            .f32(cap_shadow)
            .f32(mod_lane)
            .bool(round)
            .bool(gradient);
        let k = match body {
            KnobBody::Solid => k.u64(0),
            KnobBody::Donut { ring, width } => k.u64(1).f32(ring).f32(width),
            KnobBody::Floating { shadow } => k.u64(2).f32(shadow),
            KnobBody::Outline { rim } => k.u64(3).f32(rim),
            KnobBody::Hollow => k.u64(4),
            KnobBody::Machined => k.u64(5),
        };
        match pointer {
            Some(Pointer {
                from,
                to,
                width,
                dot,
                tone: _,
            }) => k.u64(1).f32(from).f32(to).f32(width).f32(dot),
            None => k.u64(0),
        }
    }
}

impl Default for KnobStyle {
    fn default() -> Self {
        Self::studio()
    }
}

/// A knob bound to `v`. Drag vertically over its throw; double-click for the default.
#[derive(Clone)]
pub struct Knob<'t> {
    t: &'t Tokens,
    v: &'t dyn Value,
    memo: MemoToken,
    id: Id,
    norm: f64,
    hover: f32,
    press: f32,
    hovered: bool,
    active: bool,
    focus: bool,
    a11y: bool,
    style: KnobStyle,
    polarity: Polarity,
    arc: KnobArc,
    modulation: Option<ModSpan>,
    mod_reach: Option<ModReach>,
    glyph: Option<DialGlyph>,
    value_pill: KnobValuePill,
    size: Option<f32>,
    ticks: Ticks,
    ring_color: Option<Color>,
    disabled: bool,
    reserve_readout: Option<Cow<'t, str>>,
    captions: Option<KnobCaptions>,
    fill: bool,
}

impl std::fmt::Debug for Knob<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Knob")
            .field("id", &self.id)
            .field("norm", &self.norm)
            .field("style", &self.style)
            .field("polarity", &self.polarity)
            .field("arc", &self.arc)
            .field("modulation", &self.modulation)
            .field("glyph", &self.glyph)
            .field("value_pill", &self.value_pill)
            .field("size", &self.size)
            .field("disabled", &self.disabled)
            .field("captions", &self.captions)
            .finish_non_exhaustive()
    }
}

/// A knob that leaves the wheel to the list it sits in.
pub fn knob<'t, V: Value + 't>(ui: &mut morf::Ui, t: &'t Tokens, v: &'t mut V) -> Knob<'t> {
    knob_with(ui, t, v, &DragValue::knob().no_wheel())
}

/// A disabled [`knob`] that cancels any open drag, rejects pointer/wheel/keyboard input on the
/// transition frame, and renders dimmed.
pub fn knob_disabled<'t, V: Value + 't>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &'t mut V,
) -> Knob<'t> {
    knob_with(ui, t, v, &DragValue::knob().no_wheel().enabled(false))
}

/// A [`knob`] dragged with `drag`. Mirrors `!drag.is_enabled()` into the knob's disabled state.
pub fn knob_with<'t, V: Value + 't>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &'t mut V,
    drag: &DragValue<'_>,
) -> Knob<'t> {
    let norm = Cx::new(ui).drag(v, drag);
    let id = v.hit_id();
    let polarity = if v.bipolar() {
        Polarity::Bipolar
    } else {
        Polarity::Unipolar
    };
    Knob {
        t,
        v,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        press: morf_kit::press(ui, t, id),
        hovered: ui.hovered(id),
        active: ui.active(id),
        focus: ui.focus_visible(id),
        a11y: ui.accessibility(),
        id,
        norm,
        style: KnobStyle::from_tokens(t),
        polarity,
        arc: KnobArc::Standard,
        modulation: None,
        mod_reach: None,
        glyph: None,
        value_pill: KnobValuePill::Off,
        size: None,
        ticks: Ticks::NONE,
        ring_color: None,
        disabled: !drag.is_enabled(),
        reserve_readout: None,
        captions: None,
        fill: false,
    }
}

impl<'t> Knob<'t> {
    #[must_use]
    pub fn style(mut self, style: KnobStyle) -> Self {
        self.style = style;
        self
    }
    #[must_use]
    pub fn polarity(mut self, polarity: Polarity) -> Self {
        self.polarity = polarity;
        self
    }
    #[must_use]
    pub fn bipolar(mut self, on: bool) -> Self {
        self.polarity = if on {
            Polarity::Bipolar
        } else {
            Polarity::Unipolar
        };
        self
    }
    /// Selects how the value maps onto the 270° progress ring (defaults to [`KnobArc::Standard`]).
    #[must_use]
    pub fn arc(mut self, arc: KnobArc) -> Self {
        self.arc = arc;
        self
    }
    /// Draws a secondary modulation arc from `norm` to `(norm + delta).clamp(0.0, 1.0)`.
    #[must_use]
    pub fn modulation(mut self, delta: f32) -> Self {
        self.modulation = Some(ModSpan::new(delta));
        self
    }
    /// Draws a secondary modulation arc with an optional colour role override.
    #[must_use]
    pub fn mod_span(mut self, span: ModSpan) -> Self {
        self.modulation = Some(span);
        self
    }
    /// Draws a multi-route modulation reach `(lo..=hi)` plus optional instantaneous live arc.
    #[must_use]
    pub fn mod_reach(mut self, reach: ModReach) -> Self {
        self.mod_reach = Some(reach);
        self
    }
    /// Draws a centered procedural vector instrument glyph inside the dial.
    #[must_use]
    pub fn glyph(mut self, g: DialGlyph) -> Self {
        self.glyph = Some(g);
        self
    }
    /// Configures an optional floating hover/drag value pill pinned above or below the knob
    /// without inflating its resting layout bounds.
    #[must_use]
    pub fn value_pill(mut self, pill: KnobValuePill) -> Self {
        self.value_pill = pill;
        self
    }
    /// Convenience builder for [`KnobValuePill::Above`].
    #[must_use]
    pub fn hover_value_pill(self) -> Self {
        self.value_pill(KnobValuePill::Above)
    }
    /// Overrides the dial face diameter in logical pixels (defaults to `Tokens::size.knob`).
    #[must_use]
    pub fn size(mut self, px: f32) -> Self {
        if px.is_finite() && px > 0.0 {
            self.size = Some(px);
        }
        self
    }
    /// Draws snap/detent tick marks at normalized positions `at` (`0.0..=1.0`) on supported
    /// faces (`Solid`, `Outline`, `Floating`, `Donut`, `Machined`). Brighter while `active`.
    #[must_use]
    pub fn ticks(mut self, at: &[f32], active: bool) -> Self {
        self.ticks = Ticks::new(at, active);
        self
    }
    /// Overrides the body (cap / donut ring) colour in place of `KnobStyle::face`.
    #[must_use]
    pub fn ring_color(mut self, c: Color) -> Self {
        self.ring_color = Some(c);
        self
    }
    /// Visually dims the knob and disables hit-testing/focus on the emitted element.
    ///
    /// Note: [`knob`] and [`knob_with`] drive [`DragValue`] before returning [`Knob`], so calling
    /// `.disabled(true)` after [`knob`] cannot cancel an already-open drag or block input on the
    /// transition frame. For immediate mid-drag cancellation and transition-frame gating, pass
    /// `DragValue::knob().enabled(!disabled)` to [`knob_with`], call [`knob_disabled`], or use
    /// [`crate::ValueControl::disabled`].
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Reserves minimum readout width using `sample` (e.g. `"-24.0 dB"`) so live value updates
    /// never shift neighbouring controls. Empty strings are ignored.
    #[must_use]
    pub fn reserve_readout(mut self, sample: impl Into<Cow<'t, str>>) -> Self {
        let sample = sample.into();
        self.reserve_readout = (!sample.is_empty()).then_some(sample);
        self
    }
    /// Chooses caption placement relative to the dial face, overriding `KnobStyle::{captions,
    /// readout_above}`.
    #[must_use]
    pub fn captions(mut self, mode: KnobCaptions) -> Self {
        self.captions = Some(mode);
        self
    }
    /// Places the value readout above the label beneath the face (`KnobStyle::readout_above`).
    /// Also updates [`Self::captions`] when it is already set to [`KnobCaptions::Below`] or
    /// [`KnobCaptions::BelowReadoutTop`].
    #[must_use]
    pub fn readout_above(mut self, above: bool) -> Self {
        self.style.readout_above = above;
        if matches!(
            self.captions,
            Some(KnobCaptions::Below | KnobCaptions::BelowReadoutTop)
        ) {
            self.captions = Some(if above {
                KnobCaptions::BelowReadoutTop
            } else {
                KnobCaptions::Below
            });
        }
        self
    }
    /// The face fills the box its parent gives it, captions included, instead of the knob size.
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    /// The value `0..=1` it draws.
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    /// The bound value's formatted readout text after this frame's gesture step.
    #[must_use]
    pub fn text(&self) -> String {
        self.v.text()
    }
    /// Current eased hover progress (`0.0..=1.0`), sampled once for this frame.
    #[must_use]
    pub const fn hover(&self) -> f32 {
        self.hover
    }
    /// Current eased press progress (`0.0..=1.0`), sampled once for this frame.
    #[must_use]
    pub const fn press(&self) -> f32 {
        self.press
    }
    /// Composes `[hollow_ring_face.size(face_px, face_px).pass_through(), readout.pass_through()]`
    /// inside a unified interactive pill capsule bound to `v.hit_id()`, so pointer drag,
    /// double-click reset, keyboard focus, hover, press, and accessibility slider semantics span
    /// 100% of the capsule (both ring and readout) with a single [`morf_kit::hover`] sample.
    #[must_use]
    pub fn capsule(self, face_px: f32, readout: El) -> El {
        let (t, norm) = (self.t, self.norm as f32);
        let args = FaceArgs {
            style: self.style,
            polarity: self.polarity,
            arc: self.arc,
            modulation: self.modulation,
            mod_reach: self.mod_reach,
            glyph: self.glyph,
            norm,
            hover: if self.disabled { 0.0 } else { self.hover },
            press: if self.disabled { 0.0 } else { self.press },
            focus: false,
            ticks: self.ticks,
            ring: self.ring_color,
        };
        let pal = resolve_face(t, &args);
        let fkey = face_key(t, &args, &pal);
        let ring = face(t, &args, &pal, fkey)
            .size(face_px, face_px)
            .fixed()
            .pass_through();
        let a11y = if self.a11y {
            A11y::new(self.v.label(), "slider").value(self.v.text())
        } else {
            A11y::new(self.v.label(), "slider")
        };
        let mut el = row([ring, readout.pass_through()])
            .gap(XS)
            .align(Align::Center)
            .radius(t.radius.pill);
        if self.disabled {
            el = el.disabled().opacity(0.42);
        } else {
            el = el.cursor(Cursor::NsResize);
            if self.focus {
                // Capsule has no opaque fill; Ring::Inset avoids a solid focus-color rectangle behind it.
                el = plane::apply_ring(el, t, Ring::Inset);
            }
        }
        el.control(a11y).id(self.id)
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

/// Standalone painted knob face (no captions or internal gesture driver), for design crates
/// whose host owns gesture routing, modulation assignment, or custom labels.
#[derive(Debug, Clone)]
pub struct KnobFace<'t> {
    t: &'t Tokens,
    args: FaceArgs,
    size: Option<f32>,
    fill: bool,
}

/// Builds a standalone knob face at normalized position `norm` (`0..=1`) in `t`'s family style.
#[must_use]
pub fn knob_face(t: &Tokens, norm: f32) -> KnobFace<'_> {
    KnobFace {
        t,
        args: FaceArgs {
            style: KnobStyle::from_tokens(t),
            polarity: Polarity::Unipolar,
            arc: KnobArc::Standard,
            modulation: None,
            mod_reach: None,
            glyph: None,
            norm: norm.clamp(0.0, 1.0),
            hover: 0.0,
            press: 0.0,
            focus: false,
            ticks: Ticks::NONE,
            ring: None,
        },
        size: None,
        fill: false,
    }
}

impl KnobFace<'_> {
    #[must_use]
    pub fn style(mut self, style: KnobStyle) -> Self {
        self.args.style = style;
        self
    }
    #[must_use]
    pub fn polarity(mut self, polarity: Polarity) -> Self {
        self.args.polarity = polarity;
        self
    }
    #[must_use]
    pub fn bipolar(mut self, on: bool) -> Self {
        self.args.polarity = if on {
            Polarity::Bipolar
        } else {
            Polarity::Unipolar
        };
        self
    }
    /// Selects how the value maps onto the 270° progress ring (defaults to [`KnobArc::Standard`]).
    #[must_use]
    pub fn arc(mut self, arc: KnobArc) -> Self {
        self.args.arc = arc;
        self
    }
    #[must_use]
    pub fn hover(mut self, hover: f32) -> Self {
        self.args.hover = hover.clamp(0.0, 1.0);
        self
    }
    #[must_use]
    pub fn press(mut self, press: f32) -> Self {
        self.args.press = press.clamp(0.0, 1.0);
        self
    }
    #[must_use]
    pub fn focus(mut self, focus: bool) -> Self {
        self.args.focus = focus;
        self
    }
    #[must_use]
    pub fn modulation(mut self, delta: f32) -> Self {
        self.args.modulation = Some(ModSpan::new(delta));
        self
    }
    #[must_use]
    pub fn mod_span(mut self, span: ModSpan) -> Self {
        self.args.modulation = Some(span);
        self
    }
    #[must_use]
    pub fn mod_reach(mut self, reach: ModReach) -> Self {
        self.args.mod_reach = Some(reach);
        self
    }
    /// Tick marks at the normalized snap positions `at` on [`KnobBody::Solid`],
    /// [`KnobBody::Outline`], [`KnobBody::Floating`], [`KnobBody::Donut`], and
    /// [`KnobBody::Machined`] faces: faint at rest, brighter while `active` (snapping live).
    /// Inputs exceeding [`MAX_TICKS`] are uniformly decimated while preserving the `0.5` center
    /// symmetrically (and endpoints when uncentered or stride-aligned).
    #[must_use]
    pub fn ticks(mut self, at: &[f32], active: bool) -> Self {
        self.args.ticks = Ticks::new(at, active);
        self
    }
    /// Paints the body (the [`KnobBody::Donut`] ring, or the cap) in `c` instead of the style's
    /// `face` tone, for a design crate whose ring colour is not one of the kit's tones.
    #[must_use]
    pub fn ring_color(mut self, c: Color) -> Self {
        self.args.ring = Some(c);
        self
    }
    #[must_use]
    pub fn glyph(mut self, g: DialGlyph) -> Self {
        self.args.glyph = Some(g);
        self
    }
    #[must_use]
    pub fn size(mut self, px: f32) -> Self {
        self.size = Some(px);
        self
    }
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for KnobFace<'_> {
    fn into_el(self) -> El {
        let pal = resolve_face(self.t, &self.args);
        let key = face_key(self.t, &self.args, &pal);
        let el = face(self.t, &self.args, &pal, key);
        if self.fill {
            el.w(Len::Pct(100.0)).h(Len::Pct(100.0))
        } else {
            let side = self.size.unwrap_or(self.t.size.knob);
            el.size(side, side).fixed()
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FaceArgs {
    style: KnobStyle,
    polarity: Polarity,
    arc: KnobArc,
    modulation: Option<ModSpan>,
    mod_reach: Option<ModReach>,
    glyph: Option<DialGlyph>,
    norm: f32,
    hover: f32,
    press: f32,
    focus: bool,
    ticks: Ticks,
    /// Body colour override (see [`KnobFace::ring_color`]).
    ring: Option<Color>,
}

/// Maximum number of snap ticks stored on a face (matches `morf_kit::snap::MAX_COARSE_TICKS`).
/// Denser inputs are uniformly decimated rather than dropped.
pub const MAX_TICKS: usize = 64;

/// Picks a symmetry-friendly stride `>= s_min` that divides `span_steps` when a divisor exists
/// within `2 * s_min`.
fn choose_uniform_stride(span_steps: usize, s_min: usize) -> usize {
    if s_min <= 1 || span_steps == 0 {
        return 1;
    }
    let cap = (s_min.saturating_mul(2)).min(span_steps);
    for d in s_min..=cap {
        if span_steps.is_multiple_of(d) {
            return d;
        }
    }
    s_min
}

/// Finds the index of the tick closest to `0.5` within `1e-3`, if present.
fn find_center_tick(ticks: &[f32]) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, &t) in ticks.iter().enumerate() {
        let d = (t - 0.5).abs();
        if d <= 1e-3 && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

/// Selects indices from a sorted slice using uniform stride `stride`, anchored at `mid` when
/// present so `0.5` and symmetry are preserved.
fn emit_strided(
    ticks: &[f32],
    stride: usize,
    mid: Option<usize>,
    min_endpoint_gap: f32,
    out: &mut [f32; MAX_TICKS],
) -> usize {
    let n = ticks.len();
    if n == 0 {
        return 0;
    }
    if stride <= 1 && n <= MAX_TICKS {
        out[..n].copy_from_slice(ticks);
        return n;
    }
    let mut len = 0usize;
    if let Some(m) = mid {
        let left_steps = m / stride;
        for k in (1..=left_steps).rev() {
            if len < MAX_TICKS {
                out[len] = ticks[m - k * stride];
                len += 1;
            }
        }
        if len < MAX_TICKS {
            out[len] = ticks[m];
            len += 1;
        }
        let right_steps = (n - 1 - m) / stride;
        for k in 1..=right_steps {
            if len < MAX_TICKS {
                out[len] = ticks[m + k * stride];
                len += 1;
            }
        }
    } else {
        let mut i = 0usize;
        let mut last_idx = 0usize;
        while i < n && len < MAX_TICKS {
            out[len] = ticks[i];
            len += 1;
            last_idx = i;
            i += stride;
        }
        if last_idx < n - 1
            && len < MAX_TICKS
            && ticks[n - 1] - ticks[last_idx] >= min_endpoint_gap - 1e-5
        {
            out[len] = ticks[n - 1];
            len += 1;
        }
    }
    len
}

/// Sanitizes, sorts, deduplicates, and (if `len > MAX_TICKS`) uniformly decimates normalized tick
/// positions into a fixed [`MAX_TICKS`] buffer while preserving the `0.5` center symmetrically
/// (and endpoints when uncentered or stride-aligned).
pub(crate) fn collect_ticks(at: &[f32]) -> ([f32; MAX_TICKS], u8) {
    let mut clean: Vec<f32> = at
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0))
        .collect();
    if clean.is_empty() {
        return ([0.0; MAX_TICKS], 0);
    }
    clean.sort_by(f32::total_cmp);
    clean.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let mut buf = [0.0_f32; MAX_TICKS];
    let n = clean.len();
    if n <= MAX_TICKS {
        buf[..n].copy_from_slice(&clean);
        return (buf, n as u8);
    }

    let mid = find_center_tick(&clean);
    let stride = if let Some(m) = mid {
        let mut s = n.div_ceil(MAX_TICKS).max(2);
        while 1 + m / s + (n - 1 - m) / s > MAX_TICKS {
            s += 1;
        }
        if m > 0 && m * 2 + 1 == n {
            choose_uniform_stride(m, s)
        } else {
            s
        }
    } else {
        let mut s = n.div_ceil(MAX_TICKS).max(2);
        while 1 + (n - 1) / s + usize::from(!(n - 1).is_multiple_of(s)) > MAX_TICKS {
            s += 1;
        }
        choose_uniform_stride(n - 1, s)
    };
    let len = emit_strided(&clean, stride, mid, 0.0, &mut buf);
    (buf, len as u8)
}

/// Uniformly decimates sorted normalized `ticks` so adjacent ticks are at least `min_step` apart
/// in normalized space, preserving the `0.5` center symmetrically (and endpoints when uncentered
/// or stride-aligned).
pub(crate) fn decimate_ticks(ticks: &[f32], min_step: f32, out: &mut [f32; MAX_TICKS]) -> usize {
    let n = ticks.len().min(MAX_TICKS);
    if n == 0 {
        return 0;
    }
    if n == 1 || !min_step.is_finite() || min_step <= 0.0 {
        out[..n].copy_from_slice(&ticks[..n]);
        return n;
    }

    let src = &ticks[..n];
    let mut min_gap = f32::INFINITY;
    let mut max_gap = 0.0_f32;
    for w in src.windows(2) {
        let g = (w[1] - w[0]).max(0.0);
        min_gap = min_gap.min(g);
        max_gap = max_gap.max(g);
    }
    let is_uniform = max_gap <= min_gap * 1.5 + 1e-4;

    let mut stage1 = [0.0_f32; MAX_TICKS];
    let stage1_len = if is_uniform {
        let span = (src[n - 1] - src[0]).max(0.0);
        let avg_gap = span / (n - 1) as f32;
        let s_min = if avg_gap < min_step - 1e-6 {
            (min_step / avg_gap.max(1e-6)).ceil().max(2.0) as usize
        } else {
            1
        };
        let mid = find_center_tick(src);
        if s_min <= 1 {
            stage1[..n].copy_from_slice(src);
            n
        } else if let Some(m) = mid {
            let stride = if m > 0 && m * 2 + 1 == n {
                choose_uniform_stride(m, s_min)
            } else {
                s_min
            };
            emit_strided(src, stride, Some(m), min_step, &mut stage1)
        } else {
            let stride = choose_uniform_stride(n - 1, s_min);
            emit_strided(src, stride, None, min_step, &mut stage1)
        }
    } else {
        stage1[..n].copy_from_slice(src);
        n
    };

    // Fast path: uniform grids already satisfy `min_step` everywhere after Stage 1.
    let s1 = &stage1[..stage1_len];
    if s1.windows(2).all(|w| w[1] - w[0] >= min_step - 1e-5) {
        out[..stage1_len].copy_from_slice(s1);
        return stage1_len;
    }

    // Stage 2: local spacing guard for non-uniform clusters (e.g. powers-of-two / decades).
    if let Some(c_idx) = find_center_tick(s1) {
        let mut left = [0.0_f32; MAX_TICKS];
        let mut left_len = 0usize;
        let mut last = s1[c_idx];
        for &v in s1[..c_idx].iter().rev() {
            if last - v >= min_step - 1e-5 {
                left[left_len] = v;
                left_len += 1;
                last = v;
            }
        }
        let mut len = 0usize;
        for &v in left[..left_len].iter().rev() {
            out[len] = v;
            len += 1;
        }
        out[len] = s1[c_idx];
        len += 1;
        let mut last = s1[c_idx];
        for &v in &s1[c_idx + 1..] {
            if v - last >= min_step - 1e-5 {
                out[len] = v;
                len += 1;
                last = v;
            }
        }
        len
    } else {
        let mut len = 0usize;
        let mut last = f32::NEG_INFINITY;
        for &v in s1 {
            if v - last >= min_step - 1e-5 {
                out[len] = v;
                len += 1;
                last = v;
            }
        }
        len
    }
}

/// Snap-increment tick marks on a [`KnobBody::Donut`], [`KnobBody::Machined`], or
/// [`KnobBody::Floating`] face, at normalized positions.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ticks {
    at: [f32; MAX_TICKS],
    len: u8,
    /// Snapping is live (the snap modifier is held on this knob): ticks draw brighter.
    active: bool,
}

impl Ticks {
    const NONE: Self = Self {
        at: [0.0; MAX_TICKS],
        len: 0,
        active: false,
    };

    fn new(at: &[f32], active: bool) -> Self {
        let (buf, len) = collect_ticks(at);
        Self {
            at: buf,
            len,
            active,
        }
    }

    fn as_slice(&self) -> &[f32] {
        &self.at[..usize::from(self.len)]
    }
}

#[derive(Debug, Clone, Copy)]
struct FacePalette {
    track: Color,
    slit: Color,
    face: Option<Color>,
    rim: Option<Color>,
    arc: Color,
    ink: Color,
    glyph_c: Option<Color>,
    focus: Option<Color>,
    mark: Option<Color>,
    detent: Option<Color>,
    mod_c: Option<Color>,
    /// Resolved inlaid snap-dot appearance on [`KnobBody::Solid`], [`KnobBody::Outline`],
    /// [`KnobBody::Floating`], [`KnobBody::Donut`], and [`KnobBody::Machined`] faces.
    notch: Option<Notch>,
    /// Resolved 5-layer machined cap, bevel, rim, and pointer groove colors for
    /// [`KnobBody::Machined`].
    machined: Option<MachinedPalette>,
}

/// Resolved snap-increment dot opacity.
#[derive(Debug, Clone, Copy)]
struct Notch {
    alpha: f32,
}

/// Resolved colors for [`KnobBody::Machined`] cap layers and rim-inset pointer groove.
#[derive(Debug, Clone, Copy)]
struct MachinedPalette {
    cap: Color,
    bevel_hi: Color,
    bevel_lo: Color,
    rim: Color,
    pointer: Color,
    pointer_backing: Option<Color>,
}

fn resolve_face(t: &Tokens, a: &FaceArgs) -> FacePalette {
    let s = a.style;
    let hollow = matches!(s.body, KnobBody::Hollow);
    let machined = matches!(s.body, KnobBody::Machined);
    let flat_solid = matches!(s.body, KnobBody::Solid) && !s.gradient;
    let ink = t.tone(Tone::Ink);
    let well = t.tone(Tone::Well);
    let dark_theme = well.0.l < ink.0.l;
    let arc = if a.hover == 0.0 {
        t.tone(s.arc)
    } else {
        t.tone(s.arc).mix(ink, a.hover * 0.25)
    };
    let track = if hollow {
        ink.with_alpha(0.038 + 0.024 * a.hover)
    } else if machined {
        let base = t.tone(s.track);
        if dark_theme {
            base.mix(ink, 0.44)
        } else {
            base.mix(ink, 0.26)
        }
    } else if flat_solid {
        // Cohesive lifted empty rail sitting halfway between panel surface and matte cap.
        let base = t.tone(s.track);
        let dim = t.tone(Tone::Dim);
        if dark_theme {
            base.mix(dim, 0.42)
        } else {
            base.mix(dim, 0.28)
        }
    } else {
        t.tone(s.track)
    };
    let glyph_c = a.glyph.map(|_| {
        t.tone(Tone::Dim)
            .mix(ink, (a.hover + a.press).clamp(0.0, 1.0))
            .mix(arc, 0.35 * a.press)
    });
    let rim = matches!(s.body, KnobBody::Outline { .. })
        .then(|| t.tone(Tone::Dim).mix(ink, a.hover * 0.3).with_alpha(0.55));
    let face_base = a.ring.or_else(|| s.face.map(|f| t.tone(f)));
    let machined_pal = machined.then_some(face_base).flatten().map(|base| {
        let lifted = if a.ring.is_some() {
            base
        } else if dark_theme {
            base.mix(ink, 0.50)
        } else {
            base.mix(Color::from_hex(0xFFFFFF), 0.12)
        };
        let cap = if a.hover > 0.0 {
            lifted.mix(Color::from_hex(0xFFFFFF), a.hover * 0.04)
        } else {
            lifted
        };
        let dark_anchor = if dark_theme {
            well.mix(Color::from_hex(0x000000), 0.45)
        } else {
            ink.mix(Color::from_hex(0x000000), 0.25)
        };
        let cap_rim = if dark_theme {
            well.mix(Color::from_hex(0x000000), 0.25)
        } else {
            ink.with_alpha(0.55)
        };
        let (pointer, pointer_backing) = if cap.0.l > 0.44 {
            (dark_anchor, None)
        } else {
            (ink, Some(Color::from_hex(0x000000).with_alpha(0.28)))
        };
        MachinedPalette {
            cap,
            bevel_hi: Color::from_hex(0xFFFFFF).with_alpha(if dark_theme { 0.34 } else { 0.55 }),
            bevel_lo: Color::from_hex(0x000000).with_alpha(if dark_theme { 0.26 } else { 0.18 }),
            rim: cap_rim,
            pointer,
            pointer_backing,
        }
    });
    FacePalette {
        track,
        slit: if hollow || flat_solid { well } else { track },
        face: face_base,
        rim,
        arc,
        ink,
        glyph_c,
        focus: a.focus.then(|| t.tone(t.chrome.focus_ring)),
        mark: (a.arc != KnobArc::Split)
            .then(|| s.pointer.map(|p| p.tone.map_or(arc, |c| t.tone(c))))
            .flatten(),
        detent: (a.polarity == Polarity::Bipolar
            && a.arc != KnobArc::Split
            && !matches!(
                s.body,
                KnobBody::Machined | KnobBody::Floating { .. } | KnobBody::Donut { .. }
            ))
        .then(|| t.tone(Tone::Dim)),
        mod_c: a
            .mod_reach
            .map(|m| {
                m.color
                    .unwrap_or_else(|| t.tone(m.tone.unwrap_or(t.chrome.mod_tone)))
            })
            .or_else(|| {
                a.modulation
                    .map(|m| t.tone(m.tone.unwrap_or(t.chrome.mod_tone)))
            }),
        notch: {
            let reveal = a.hover.max(a.press).clamp(0.0, 1.0);
            let resting_suppressed = !a.ticks.active && reveal == 0.0 && a.ticks.len > 2;
            (a.ticks.len > 0 && !resting_suppressed).then(|| {
                let alpha = if a.ticks.active {
                    0.60
                } else if a.ticks.len > 2 {
                    0.35 * reveal
                } else {
                    0.35
                };
                Notch { alpha }
            })
        },
        machined: machined_pal,
    }
}

fn face_key(t: &Tokens, a: &FaceArgs, p: &FacePalette) -> u64 {
    let k = a
        .style
        .key(CanvasKey::new(0x6b6e_6f62))
        .f32(a.norm)
        .f32(a.hover)
        .f32(a.press)
        .u64(a.polarity as u64)
        .u64(a.arc as u64)
        .u64(a.glyph.map_or(0, |g| 1 + g as u64))
        .f32(t.chrome.focus_width)
        .f32(t.stroke.hairline)
        .f32(t.chrome.gradient_tail)
        .color(p.track)
        .opt_color(p.face)
        .opt_color(p.rim)
        .color(p.arc)
        .color(p.ink)
        .opt_color(p.glyph_c)
        .opt_color(p.focus)
        .opt_color(p.mark)
        .opt_color(p.detent)
        .opt_color(p.mod_c)
        .u64(u64::from(p.notch.is_some()))
        .f32(p.notch.map_or(0.0, |n| n.alpha));
    let k = match p.machined {
        Some(mp) => k
            .u64(1)
            .color(mp.cap)
            .color(mp.bevel_hi)
            .color(mp.bevel_lo)
            .color(mp.rim)
            .color(mp.pointer)
            .opt_color(mp.pointer_backing),
        None => k.u64(0),
    };
    let k = a.ticks.as_slice().iter().fold(
        k.u64(u64::from(a.ticks.len)).bool(a.ticks.active),
        |k, &at| k.f32(at),
    );
    let k = a
        .modulation
        .map_or_else(|| k.u64(0), |m| k.u64(1).f32(m.delta));
    a.mod_reach
        .map_or_else(
            || k.u64(0),
            |m| {
                let k = k.u64(1).f32(m.lo).f32(m.hi);
                m.live.map_or_else(|| k.u64(0), |l| k.u64(1).f32(l))
            },
        )
        .finish()
}

fn draw_dial_glyph(out: &mut Vec<Draw>, c: Point, gr: f32, glyph: DialGlyph, gc: Color) {
    if gr <= 0.5 {
        return;
    }
    let pt = |dx: f32, dy: f32| Point::new(c.x + dx * gr, c.y + dy * gr);
    let mut st = stroke(1.4, true);
    st.join = Join::Round;
    match glyph {
        DialGlyph::Phase => {
            out.push(Draw::stroke(disc(c, 0.72 * gr), solid(gc), st.clone()));
            out.push(Draw::stroke(
                Path::polyline(&[pt(-0.82, 0.82), pt(0.82, -0.82)]),
                solid(gc),
                st,
            ));
        }
        DialGlyph::Click => {
            let pts = [
                pt(-0.84, 0.24),
                pt(-0.36, 0.24),
                pt(-0.10, -0.82),
                pt(0.16, 0.64),
                pt(0.38, 0.08),
                pt(0.84, 0.08),
            ];
            out.push(Draw::stroke(Path::polyline(&pts), solid(gc), st));
        }
        DialGlyph::Length => {
            let mut p = Path::new();
            p.move_to(pt(-0.85, 0.0)).line_to(pt(0.85, 0.0));
            p.move_to(pt(-0.47, -0.38))
                .line_to(pt(-0.85, 0.0))
                .line_to(pt(-0.47, 0.38));
            p.move_to(pt(0.47, -0.38))
                .line_to(pt(0.85, 0.0))
                .line_to(pt(0.47, 0.38));
            out.push(Draw::stroke(p, solid(gc), st));
        }
        DialGlyph::Gain => {
            let mut cone = Path::new();
            cone.move_to(pt(-0.82, -0.26))
                .line_to(pt(-0.52, -0.26))
                .line_to(pt(-0.14, -0.62))
                .line_to(pt(-0.14, 0.62))
                .line_to(pt(-0.52, 0.26))
                .line_to(pt(-0.82, 0.26))
                .close();
            out.push(Draw::fill(cone, solid(gc)));
            let wc = pt(-0.08, 0.0);
            let mut w1 = Path::new();
            w1.arc(wc, 0.46 * gr, -0.58, 1.16);
            out.push(Draw::stroke(w1, solid(gc), st.clone()));
            let mut w2 = Path::new();
            w2.arc(wc, 0.82 * gr, -0.68, 1.36);
            out.push(Draw::stroke(w2, solid(gc), st));
        }
        DialGlyph::Tilt => {
            let mut base_st = stroke(1.15, true);
            base_st.join = Join::Round;
            let mut fulcrum = Path::new();
            fulcrum.move_to(pt(-0.56, 0.0)).line_to(pt(0.56, 0.0));
            fulcrum.move_to(pt(0.0, 0.05)).line_to(pt(0.0, 0.38));
            out.push(Draw::stroke(fulcrum, solid(gc.with_alpha(0.42)), base_st));
            let (p0, p1) = (pt(-0.82, 0.48), pt(0.82, -0.48));
            out.push(Draw::stroke(Path::polyline(&[p0, p1]), solid(gc), st));
            let dr = (0.16 * gr).max(1.35);
            out.push(Draw::fill(disc(p0, dr), solid(gc)));
            out.push(Draw::fill(disc(p1, dr), solid(gc)));
        }
    }
}

/// Rest-anchored inlaid micro-dot radius and orbital radius for [`KnobBody::Machined`] and
/// [`KnobBody::Floating`] rings. Splits the difference between rest and hover track centrelines
/// without reading `hover`, so dots stay completely stationary across hover transitions and stay
/// cleanly inside both the rest and hovered ring edges.
fn ring_dot_geometry(s: KnobStyle, rad: f32, ring_r: f32, w: f32) -> (f32, f32) {
    let growth = (s.hover_width - s.width).max(0.0) * rad;
    let dot_r = (rad * 0.028).clamp(0.7, 1.0).min(w * 0.25);
    let shift = (growth * 0.25).min((w * 0.5 - dot_r - 0.35).max(0.0));
    (ring_r + shift, dot_r)
}

/// Computes the combined on-arc modulation span (union of `bounds` and `live` reach spans, or
/// fallback `ModSpan`) when modulation paints onto the value track rather than an outer rim lane.
fn on_arc_mod_span(
    lane: bool,
    reach_bounds: Option<(f32, f32)>,
    reach_live: Option<(f32, f32)>,
    mod_span: Option<(f32, f32)>,
) -> Option<(f32, f32)> {
    if lane {
        return None;
    }
    let reach = match (reach_bounds, reach_live) {
        (Some((blo, bhi)), Some((llo, lhi))) => Some((blo.min(llo), bhi.max(lhi))),
        (a, b) => a.or(b),
    };
    reach.or(mod_span)
}

/// Paints inverted inlaid micro-dots inside the value ring (`p.track` over lit arc / modulation,
/// `p.arc` over unfilled track), fading smoothly near track ends and value fill edges.
#[expect(clippy::too_many_arguments, reason = "internal inlaid dot painter")]
fn draw_ring_dots(
    out: &mut Vec<Draw>,
    c: Point,
    tick_r: f32,
    dot_r: f32,
    ticks: &[f32],
    lo: f32,
    hi: f32,
    mod_span: Option<(f32, f32)>,
    track_col: Color,
    arc_col: Color,
    alpha: f32,
) {
    if dot_r <= 0.25 || tick_r <= 0.5 || alpha <= 0.0 {
        return;
    }
    let arc_px = (tick_r * 1.5 * std::f32::consts::PI).max(1.0);
    let min_step = 7.0 / arc_px;
    let mut kept = [0.0_f32; MAX_TICKS];
    let len = decimate_ticks(ticks, min_step, &mut kept);
    let has_arc = hi - lo > 1e-4;
    for &at in &kept[..len] {
        let d = [0.0_f32, 1.0, lo, hi]
            .into_iter()
            .map(|e| (at - e).abs() * arc_px)
            .fold(f32::MAX, f32::min);
        let clear = ((d - dot_r) / dot_r).clamp(0.0, 1.0);
        if clear <= 0.0 {
            continue;
        }
        let on_arc = has_arc && at > lo && at < hi;
        let on_mod = mod_span.is_some_and(|(mlo, mhi)| mhi - mlo > 1e-4 && at > mlo && at < mhi);
        let col = if on_arc || on_mod { track_col } else { arc_col };
        out.push(Draw::fill(
            disc(on_sweep(c, tick_r, at), dot_r),
            solid(col.with_alpha(alpha * clear)),
        ));
    }
}

/// Paints micro-dots on a flat [`KnobBody::Donut`] inner ring (full circle, so endpoints stay
/// visible and only positions near `norm` fade where a pointer crosses).
#[expect(clippy::too_many_arguments, reason = "internal donut dot painter")]
fn draw_donut_dots(
    out: &mut Vec<Draw>,
    c: Point,
    tick_r: f32,
    dot_r: f32,
    ticks: &[f32],
    norm: f32,
    has_pointer: bool,
    ink: Color,
    alpha: f32,
) {
    if dot_r <= 0.25 || tick_r <= 0.5 || alpha <= 0.0 {
        return;
    }
    let arc_px = (tick_r * 1.5 * std::f32::consts::PI).max(1.0);
    let min_step = 7.0 / arc_px;
    let mut kept = [0.0_f32; MAX_TICKS];
    let len = decimate_ticks(ticks, min_step, &mut kept);
    for &at in &kept[..len] {
        let clear = if has_pointer {
            let d = (at - norm).abs() * arc_px;
            ((d - dot_r) / dot_r).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if clear <= 0.0 {
            continue;
        }
        out.push(Draw::fill(
            disc(on_sweep(c, tick_r, at), dot_r),
            solid(ink.with_alpha(alpha * clear)),
        ));
    }
}

fn face(t: &Tokens, a: &FaceArgs, p: &FacePalette, key: u64) -> El {
    let s = a.style;
    let p = *p;
    let mod_info = a
        .modulation
        .and_then(|m| m.span(a.norm).map(|sp| (sp, m.delta < 0.0, p.mod_c)));
    let reach_info = a.mod_reach.and_then(|m| {
        let mc = p.mod_c?;
        let bounds = m.bounds();
        let live = m.live_span(a.norm);
        (bounds.is_some() || live.is_some()).then_some((bounds, live, mc))
    });
    let (hair, fw, tail_alpha) = (
        t.stroke.hairline,
        t.chrome.focus_width,
        t.chrome.gradient_tail.clamp(0.05, 0.9),
    );
    let (norm, polarity, arc, hover, press, glyph, ticks) = (
        a.norm, a.polarity, a.arc, a.hover, a.press, a.glyph, a.ticks,
    );
    canvas_keyed(key, move |r| {
        let rad = r.w.min(r.h) / 2.0;
        let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (ring_r, w) = (rad * s.ring, rad * s.width);
        let grow = (s.hover_width - s.width).max(0.0) * hover;
        // A mod lane sits on the face's rim, `mod_lane` clear of the arc: while one is drawn
        // the arc's hover growth stops short of that gap, so the lane never covers the arc.
        let lane =
            s.mod_lane > 0.0 && (reach_info.is_some() || matches!(mod_info, Some((_, _, Some(_)))));
        let lane_w = hair;
        let mut active_w = rad * (s.width + grow);
        if lane {
            let room = rad - lane_w - rad * s.mod_lane - (ring_r - w * 0.5);
            active_w = active_w.min(room).max(w);
        }
        let active_ring = ring_r + (active_w - w) * 0.5;
        let floating = matches!(s.body, KnobBody::Floating { .. });
        let machined = matches!(s.body, KnobBody::Machined);
        let donut = matches!(s.body, KnobBody::Donut { .. });
        let hollow = matches!(s.body, KnobBody::Hollow);
        let has_ring_center_mark = floating || machined || donut;
        let (track_ring, track_w) = if floating || machined {
            (active_ring, active_w)
        } else {
            (ring_r, w)
        };
        let mut out = Vec::with_capacity(10);
        if hollow && (hover > 0.0 || press > 0.0) {
            out.push(Draw::stroke(
                disc(c, active_ring),
                solid(p.arc.with_alpha(0.018 * hover + 0.028 * press)),
                stroke(active_w * 2.1, false),
            ));
        }
        out.push(Draw::stroke(
            sweep(c, track_ring, 0.0, 1.0),
            solid(p.track),
            stroke(track_w, s.round),
        ));
        if let Some(dim) = p.detent {
            let (d0, d1) = (
                on_sweep(c, (active_ring - active_w * 0.65).max(0.0), 0.5),
                on_sweep(c, (active_ring + active_w * 0.65).min(rad), 0.5),
            );
            out.push(Draw::stroke(
                Path::polyline(&[d0, d1]),
                solid(dim.with_alpha(0.45)),
                stroke(hair, false),
            ));
        }
        let cap_turn = if s.round && active_ring > 1e-3 {
            ((active_w * 0.65) / (active_ring * std::f32::consts::TAU)).clamp(0.004, 0.06)
        } else {
            0.0
        };
        let sweep_paint = |lo: f32, hi: f32, tail: Color, head: Color, rev: bool| {
            if cap_turn > 0.0 {
                conic_sweep_padded(c, lo, hi, cap_turn, tail, head, rev)
            } else {
                conic_sweep(c, lo, hi, tail, head, rev)
            }
        };
        let (lo, hi) = polarity.span(norm);
        match arc {
            KnobArc::Standard => {
                if hi - lo > 1e-4 {
                    let tail = if hollow {
                        p.arc.with_alpha(0.045)
                    } else {
                        p.arc.with_alpha(tail_alpha)
                    };
                    let paint = if s.gradient {
                        sweep_paint(lo, hi, tail, p.arc, polarity.is_negative(norm))
                    } else {
                        solid(p.arc)
                    };
                    out.push(Draw::stroke(
                        sweep(c, active_ring, lo, hi),
                        paint,
                        stroke(active_w, s.round),
                    ));
                }
                if has_ring_center_mark && polarity == Polarity::Bipolar && active_ring > 0.5 {
                    // Crisp 1.5 px flush 12-o'clock accent center mark that merges seamlessly with the
                    // bipolar value arc (never pops off zero and stays unified across Machined/Floating/Donut).
                    let half_tick = (1.5 / (active_ring * 1.5 * std::f32::consts::PI).max(1.0)
                        * 0.5)
                        .clamp(0.002, 0.025);
                    out.push(Draw::stroke(
                        sweep(c, active_ring, 0.5 - half_tick, 0.5 + half_tick),
                        solid(p.arc),
                        stroke(active_w, false),
                    ));
                }
            }
            KnobArc::Split => {
                for (lo, hi) in split_spans(norm).into_iter().flatten() {
                    if hi - lo > 1e-4 {
                        out.push(Draw::stroke(
                            sweep(c, active_ring, lo, hi),
                            solid(p.arc),
                            stroke(active_w, false),
                        ));
                    }
                }
                if active_ring > 0.5 {
                    let r0 = (active_ring - active_w * 0.54).max(0.0);
                    let r1 = (active_ring + active_w * 0.54).min(rad);
                    if r1 > r0 {
                        let slit_w = (active_w * 0.20).max(hair * 1.4);
                        for at in [0.25_f32, 0.75_f32] {
                            let d0 = on_sweep(c, r0, at);
                            let d1 = on_sweep(c, r1, at);
                            out.push(Draw::stroke(
                                Path::polyline(&[d0, d1]),
                                solid(p.slit),
                                stroke(slit_w, false),
                            ));
                        }
                    }
                }
            }
        }
        // Modulation either rides the arc (`mod_lane == 0`) or runs as a hairline band on the
        // face's rim outside the arc: reach at partial strength, live span at full strength, and
        // a bright bead with a crisp dark outline at the live head (or static span head).
        let lane_spans = lane
            .then(|| {
                reach_info
                    .map(|(bounds, live, mc)| {
                        let head = live.map(|((llo, lhi), neg)| if neg { llo } else { lhi });
                        (bounds, live, head, mc)
                    })
                    .or_else(|| {
                        mod_info.and_then(|((mlo, mhi), neg, mc)| {
                            Some((
                                Some((mlo, mhi)),
                                Some(((mlo, mhi), neg)),
                                Some(if neg { mlo } else { mhi }),
                                mc?,
                            ))
                        })
                    })
            })
            .flatten();
        if let Some((bounds, live, head, mc)) = lane_spans {
            let arc_out = active_ring + active_w * 0.5;
            let band_r = rad - lane_w * 0.5;
            if let Some((rlo, rhi)) = bounds {
                out.push(Draw::stroke(
                    sweep(c, band_r, rlo, rhi),
                    solid(mc.with_alpha(if live.is_some() { 0.45 } else { 0.85 })),
                    stroke(lane_w, false),
                ));
            }
            if let Some(((llo, lhi), neg)) = live {
                let paint = if s.gradient {
                    conic_sweep(c, llo, lhi, mc.with_alpha(0.7), mc, neg)
                } else {
                    solid(mc)
                };
                out.push(Draw::stroke(
                    sweep(c, band_r, llo, lhi),
                    paint,
                    stroke(lane_w, false),
                ));
            }
            if let Some(at) = head {
                // A bead as wide as the room between the arc and the rim allows, its dark
                // outline included, so it never reaches the arc.
                let bead = ((rad - arc_out - hair) * 0.5).min(lane_w * 0.8);
                if bead > 0.0 {
                    let at_c = on_sweep(c, rad - hair * 0.5 - bead, at);
                    out.push(Draw::fill(
                        disc(at_c, bead + hair * 0.5),
                        solid(Color::from_hex(0x080A0C).with_alpha(0.75)),
                    ));
                    out.push(Draw::fill(
                        disc(at_c, bead),
                        solid(mc.mix(Color::from_hex(0xFFFFFF), 0.4)),
                    ));
                }
            }
        } else if let Some((bounds, live, mc)) = reach_info {
            if let Some((rlo, rhi)) = bounds {
                let alpha = if live.is_some() { 0.42 } else { 0.88 };
                let tail = if live.is_some() { 0.16 } else { 0.28 };
                if s.gradient {
                    let mid = norm.clamp(rlo, rhi);
                    if mid - rlo > 1e-4 {
                        out.push(Draw::stroke(
                            sweep(c, active_ring, rlo, mid),
                            sweep_paint(rlo, mid, mc.with_alpha(tail), mc.with_alpha(alpha), true),
                            stroke(active_w * 0.72, s.round),
                        ));
                    }
                    if rhi - mid > 1e-4 {
                        out.push(Draw::stroke(
                            sweep(c, active_ring, mid, rhi),
                            sweep_paint(mid, rhi, mc.with_alpha(tail), mc.with_alpha(alpha), false),
                            stroke(active_w, s.round),
                        ));
                    }
                } else {
                    out.push(Draw::stroke(
                        sweep(c, active_ring, rlo, rhi),
                        solid(mc.with_alpha(alpha)),
                        stroke(active_w, s.round),
                    ));
                }
            }
            if let Some(((llo, lhi), neg)) = live {
                let paint = if s.gradient {
                    sweep_paint(llo, lhi, mc.with_alpha(0.55), mc, neg)
                } else {
                    solid(mc)
                };
                out.push(Draw::stroke(
                    sweep(c, active_ring, llo, lhi),
                    paint,
                    stroke(active_w, s.round),
                ));
            }
        } else if let Some(((mlo, mhi), neg, Some(mc))) = mod_info {
            let paint = if s.gradient {
                sweep_paint(mlo, mhi, mc.with_alpha(0.45), mc, neg)
            } else {
                solid(mc)
            };
            out.push(Draw::stroke(
                sweep(c, active_ring, mlo, mhi),
                paint,
                stroke(if neg { active_w * 0.68 } else { active_w }, s.round),
            ));
        }
        if let Some(fill) = p.face {
            match s.body {
                KnobBody::Solid => {
                    let cap_r = (ring_r - w / 2.0 - rad * s.inset).max(0.0);
                    if cap_r > 0.0 {
                        out.push(Draw::fill(disc(c, cap_r), solid(fill)));
                    }
                    if let Some(n) = p.notch
                        && arc != KnobArc::Split
                    {
                        let (tick_r, dot_r) = ring_dot_geometry(s, rad, ring_r, w);
                        let on_arc_mod = on_arc_mod_span(
                            lane,
                            reach_info.and_then(|(b, _, _)| b),
                            reach_info.and_then(|(_, l, _)| l.map(|(sp, _)| sp)),
                            mod_info.map(|(sp, _, _)| sp),
                        );
                        draw_ring_dots(
                            &mut out,
                            c,
                            tick_r,
                            dot_r,
                            ticks.as_slice(),
                            lo,
                            hi,
                            on_arc_mod,
                            p.track,
                            p.arc,
                            n.alpha,
                        );
                    }
                }
                KnobBody::Outline { rim } => {
                    let cap_r = (ring_r - w / 2.0 - rad * s.inset).max(0.0);
                    if cap_r > 0.0 {
                        out.push(Draw::fill(disc(c, cap_r), solid(fill)));
                        if let Some(rc) = p.rim {
                            out.push(Draw::stroke(
                                disc(c, cap_r),
                                solid(rc),
                                stroke((rad * rim).max(hair), false),
                            ));
                        }
                    }
                    if let Some(n) = p.notch
                        && arc != KnobArc::Split
                    {
                        let (tick_r, dot_r) = ring_dot_geometry(s, rad, ring_r, w);
                        let on_arc_mod = on_arc_mod_span(
                            lane,
                            reach_info.and_then(|(b, _, _)| b),
                            reach_info.and_then(|(_, l, _)| l.map(|(sp, _)| sp)),
                            mod_info.map(|(sp, _, _)| sp),
                        );
                        draw_ring_dots(
                            &mut out,
                            c,
                            tick_r,
                            dot_r,
                            ticks.as_slice(),
                            lo,
                            hi,
                            on_arc_mod,
                            p.track,
                            p.arc,
                            n.alpha,
                        );
                    }
                }
                KnobBody::Floating { shadow } => {
                    let cap_r = (ring_r - w / 2.0 - rad * s.inset).max(0.0);
                    if shadow > 0.0 && cap_r > 0.0 {
                        let sh_r = cap_r + rad * shadow;
                        let sh_c = Point::new(c.x, c.y + rad * 0.022);
                        let cap_stop = (cap_r / sh_r).clamp(0.0, 0.96);
                        let mid_stop = (cap_stop + (1.0 - cap_stop) * 0.42).min(0.99);
                        let blk = Color::from_hex(0x080808);
                        out.push(Draw::fill(
                            disc(sh_c, sh_r),
                            radial_stops(
                                sh_c,
                                sh_r,
                                &[
                                    (0.0, blk.with_alpha(0.42)),
                                    (cap_stop, blk.with_alpha(0.36)),
                                    (mid_stop, blk.with_alpha(0.14)),
                                    (1.0, blk.with_alpha(0.0)),
                                ],
                            ),
                        ));
                    }
                    let cap_fill = if hover > 0.0 {
                        fill.mix(Color::from_hex(0xFFFFFF), hover * 0.04)
                    } else {
                        fill
                    };
                    out.push(Draw::fill(disc(c, cap_r), solid(cap_fill)));
                    if let Some(n) = p.notch {
                        let (tick_r, dot_r) = ring_dot_geometry(s, rad, ring_r, w);
                        let on_arc_mod = on_arc_mod_span(
                            lane,
                            reach_info.and_then(|(b, _, _)| b),
                            reach_info.and_then(|(_, l, _)| l.map(|(sp, _)| sp)),
                            mod_info.map(|(sp, _, _)| sp),
                        );
                        draw_ring_dots(
                            &mut out,
                            c,
                            tick_r,
                            dot_r,
                            ticks.as_slice(),
                            lo,
                            hi,
                            on_arc_mod,
                            p.track,
                            p.arc,
                            n.alpha,
                        );
                    }
                }
                KnobBody::Donut {
                    ring: dr,
                    width: dw,
                } => {
                    if s.cap_shadow > 0.0 {
                        // Soft drop shadow, down and slightly right: concentric ring strokes,
                        // each wider and fainter, so their stacked alpha feathers the edge.
                        let reach = rad * s.cap_shadow;
                        let sh_c = Point::new(c.x + reach * 0.3, c.y + reach * 0.55);
                        let blk = Color::from_hex(0x080808);
                        const LAYERS: u8 = 4;
                        for i in (1..=LAYERS).rev() {
                            let f = f32::from(i) / f32::from(LAYERS);
                            out.push(Draw::stroke(
                                disc(sh_c, rad * dr),
                                solid(blk.with_alpha(0.16 * (1.0 - f * 0.5))),
                                stroke(rad * dw + reach * f * 2.0, false),
                            ));
                        }
                    }
                    out.push(Draw::stroke(
                        disc(c, rad * dr),
                        solid(fill),
                        stroke(rad * dw, false),
                    ));
                    // Precision inlaid micro-dots on the flat inner donut ring.
                    if let Some(n) = p.notch {
                        let tick_r = rad * (dr + dw * 0.22);
                        let dot_r = (rad * 0.028).clamp(0.7, 1.0).min(rad * dw * 0.25);
                        draw_donut_dots(
                            &mut out,
                            c,
                            tick_r,
                            dot_r,
                            ticks.as_slice(),
                            norm,
                            s.pointer.is_some(),
                            p.ink,
                            n.alpha,
                        );
                    }
                }
                KnobBody::Machined => {
                    let cap_r = (ring_r - w / 2.0 - rad * s.inset).max(0.0);
                    if cap_r > 0.0
                        && let Some(mp) = p.machined
                    {
                        let blk = Color::from_hex(0x000000);
                        let wht = Color::from_hex(0xFFFFFF);
                        // Layer 1: tight radial contact shadow lifting the cap cleanly off the
                        // recessed moat and inner arc edge.
                        let shadow_outer = (cap_r + w * 0.48 + 1.55).min(rad);
                        if shadow_outer > cap_r + 0.25 {
                            let s0 = (cap_r / shadow_outer).clamp(0.0, 0.96);
                            let at = |frac: f32| (s0 + (1.0 - s0) * frac).min(0.995);
                            out.push(Draw::fill(
                                disc(c, shadow_outer),
                                radial_stops(
                                    c,
                                    shadow_outer,
                                    &[
                                        (0.0, blk.with_alpha(0.36)),
                                        (s0, blk.with_alpha(0.36)),
                                        (at(0.35), blk.with_alpha(0.18)),
                                        (at(0.72), blk.with_alpha(0.05)),
                                        (1.0, blk.with_alpha(0.0)),
                                    ],
                                ),
                            ));
                        }
                        // Layer 2: solid matte machined cap fill + vertical machined depth sheen.
                        out.push(Draw::fill(disc(c, cap_r), solid(mp.cap)));
                        out.push(Draw::fill(
                            disc(c, cap_r),
                            linear_stops(
                                Point::new(c.x, c.y - cap_r),
                                Point::new(c.x, c.y + cap_r),
                                &[
                                    (0.0, wht.with_alpha(0.07)),
                                    (0.48, wht.with_alpha(0.0)),
                                    (1.0, blk.with_alpha(0.10)),
                                ],
                            ),
                        ));
                        // Layer 3: fine inner top-rim chamfer highlight fading to subtle bottom recess.
                        let bevel_inset = 0.85_f32.min(cap_r * 0.14);
                        if cap_r > bevel_inset + 1.5 {
                            out.push(Draw::stroke(
                                disc(c, cap_r - bevel_inset),
                                linear_stops(
                                    Point::new(c.x, c.y - cap_r),
                                    Point::new(c.x, c.y + cap_r),
                                    &[
                                        (0.0, mp.bevel_hi),
                                        (0.52, mp.bevel_hi.with_alpha(0.0)),
                                        (1.0, mp.bevel_lo),
                                    ],
                                ),
                                stroke(bevel_inset, false),
                            ));
                        }
                        // Layer 4: razor-sharp dark outer perimeter edge stroke.
                        let rim_w = 1.15_f32.min(cap_r * 0.16).max(hair);
                        out.push(Draw::stroke(
                            disc(c, cap_r),
                            solid(mp.rim),
                            stroke(rim_w, false),
                        ));
                        // Layer 5: bolder rim-inset recessed machined pointer groove (always
                        // Cap::Round, decoupled from outer arc `s.round`).
                        if s.pointer.is_none() && arc != KnobArc::Split {
                            let line_w =
                                (cap_r * 0.22).clamp(1.65, 2.75).min(cap_r * 0.34).max(hair);
                            let r_outer =
                                (cap_r - 1.65_f32.min(cap_r * 0.24) - line_w * 0.30).max(0.5);
                            let r_inner = (cap_r * 0.24).min(r_outer * 0.65);
                            let p0 = on_sweep(c, r_inner, norm);
                            let p1 = on_sweep(c, r_outer, norm);
                            if let Some(backing) = mp.pointer_backing {
                                out.push(Draw::stroke(
                                    Path::polyline(&[p0, p1]),
                                    solid(backing),
                                    stroke(line_w + 1.15_f32.min(cap_r * 0.14), true),
                                ));
                            }
                            out.push(Draw::stroke(
                                Path::polyline(&[p0, p1]),
                                solid(mp.pointer),
                                stroke(line_w, true),
                            ));
                        }
                    }
                    // Precision inlaid micro-dots inside the value ring (rest geometry, inverted).
                    if let Some(n) = p.notch {
                        let (tick_r, dot_r) = ring_dot_geometry(s, rad, ring_r, w);
                        let on_arc_mod = on_arc_mod_span(
                            lane,
                            reach_info.and_then(|(b, _, _)| b),
                            reach_info.and_then(|(_, l, _)| l.map(|(sp, _)| sp)),
                            mod_info.map(|(sp, _, _)| sp),
                        );
                        draw_ring_dots(
                            &mut out,
                            c,
                            tick_r,
                            dot_r,
                            ticks.as_slice(),
                            lo,
                            hi,
                            on_arc_mod,
                            p.track,
                            p.arc,
                            n.alpha,
                        );
                    }
                }
                KnobBody::Hollow => {}
            }
        }
        if let (Some(g), Some(gc)) = (glyph, p.glyph_c) {
            draw_dial_glyph(&mut out, c, rad * 0.44, g, gc);
        }
        if let (Some(pt), Some(ink)) = (s.pointer, p.mark) {
            let (a, b) = (
                on_sweep(c, rad * pt.from, norm),
                on_sweep(c, rad * pt.to, norm),
            );
            if pt.width > 0.0 {
                out.push(Draw::stroke(
                    Path::polyline(&[a, b]),
                    solid(ink),
                    stroke(rad * pt.width, s.round),
                ));
            }
            if pt.dot > 0.0 {
                out.push(Draw::fill(disc(b, rad * pt.dot), solid(ink)));
            }
        }
        if let Some(ink) = p.focus {
            out.push(Draw::stroke(
                disc(c, (rad - fw * 0.5).max(0.0)),
                solid(ink),
                stroke(fw, false),
            ));
        }
        out
    })
}

fn value_pill_surface(t: &Tokens) -> plane::Surface {
    let mut surf = plane::surface(
        t,
        Role::Floating,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    surf.radius = t.radius.control;
    surf.edge = Some((t.tone(Tone::Hairline), t.stroke.hairline));
    surf
}

fn build_value_pill(
    t: &Tokens,
    id: Id,
    placement: KnobValuePill,
    text: String,
    surf: &plane::Surface,
) -> Option<El> {
    let pin = match placement {
        KnobValuePill::Off => return None,
        KnobValuePill::Above => Pin::to(id).above().align_center().gap(t.space.xs),
        KnobValuePill::Below => Pin::to(id).below().align_center().gap(t.space.xs),
    };
    let label = ink_text(t, text, Type::Caption, Face::Mono, t.tone(Tone::Ink))
        .lines(1)
        .pass_through();
    let pill = row([label])
        .center()
        .pad((t.space.s, t.space.xxs.max(2.0)))
        .plane(morf_kit::PlaneRole::Overlay)
        .id(id.join("value_pill"))
        .pass_through()
        .pin(pin);
    Some(plane::apply(pill, surf))
}

#[expect(clippy::too_many_arguments, reason = "internal memo builder")]
fn build_knob(
    t: &Tokens,
    args: &FaceArgs,
    pal: &FacePalette,
    fill: bool,
    size: Option<f32>,
    disabled: bool,
    fkey: u64,
    id: Id,
    caption_mode: KnobCaptions,
    label: Option<Cow<'static, str>>,
    text: Option<String>,
    reserve_readout: Option<Cow<'_, str>>,
    caption_surf: Option<plane::Surface>,
    value_pill: Option<(KnobValuePill, String, plane::Surface)>,
    a11y: Option<(Cow<'static, str>, String)>,
) -> El {
    let face = face(t, args, pal, fkey);
    let side = size.unwrap_or(t.size.knob);
    let horizontal_captions = matches!(
        caption_mode,
        KnobCaptions::InlineRight | KnobCaptions::InlineValueOnly
    );
    let face = if fill {
        if horizontal_captions {
            face.h(Len::Pct(100.0)).aspect(1.0)
        } else {
            face.w(Len::Pct(100.0)).grow(1.0).basis(0.0)
        }
    } else {
        face.size(side, side)
    };
    let make_val = |s: String, tone: Tone| {
        let mut val = ink_text(t, s, Type::Caption, Face::Mono, t.tone(tone));
        if let Some(ref sample) = reserve_readout {
            val = val.reserve(sample.as_ref());
        }
        val
    };
    let el = match caption_mode {
        KnobCaptions::Below => {
            let label = label.unwrap_or_default();
            let text = text.unwrap_or_default();
            let val = make_val(text, Tone::Ink);
            let val = match caption_surf {
                Some(ref cs) => {
                    plane::apply(row([val]).center().pad((t.space.xs, t.space.hair)), cs)
                }
                None => val,
            };
            col([
                face,
                ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)),
                val,
            ])
            .gap(t.space.xxs)
            .align(Align::Center)
        }
        KnobCaptions::BelowReadoutTop => {
            let label = label.unwrap_or_default();
            let text = text.unwrap_or_default();
            col([
                face,
                make_val(text, Tone::Dim),
                ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Ink)),
            ])
            .gap(t.space.xxs)
            .align(Align::Center)
        }
        KnobCaptions::Split => {
            let label = label.unwrap_or_default();
            let text = text.unwrap_or_default();
            let footer = row([
                ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1),
                make_val(text, Tone::Ink).lines(1),
            ])
            .gap(t.space.s)
            .align(Align::Center);
            col([face, footer]).gap(t.space.xxs).align(Align::Center)
        }
        KnobCaptions::InlineRight => {
            let label = label.unwrap_or_default();
            let text = text.unwrap_or_default();
            let meta = col([
                ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1),
                make_val(text, Tone::Ink).lines(1),
            ])
            .gap(t.space.hair)
            .align(Align::Start);
            row([face, meta]).gap(t.space.xs).align(Align::Center)
        }
        KnobCaptions::InlineValueOnly => {
            let text = text.unwrap_or_default();
            row([face, make_val(text, Tone::Ink).lines(1)])
                .gap(t.space.xs)
                .align(Align::Center)
        }
        KnobCaptions::None => col([face]).gap(t.space.xxs).align(Align::Center),
    };
    let el = if fill {
        el.w(Len::Pct(100.0)).h(Len::Pct(100.0))
    } else {
        el
    };
    let el = match a11y {
        Some((label, text)) => el.control(A11y::new(label, "slider").value(text)),
        // No screen reader is attached, so there is no name to build.
        None if disabled => el,
        None => el.focusable(),
    };
    let el = if disabled {
        el.disabled().opacity(0.42)
    } else {
        el.cursor(Cursor::NsResize)
    };
    let mut el = el.id(id);
    if let Some((placement, pill_text, ref pill_surf)) = value_pill
        && let Some(pill) = build_value_pill(t, id, placement, pill_text, pill_surf)
    {
        el.children.push(pill);
    }
    el
}

impl IntoEl for Knob<'_> {
    fn into_el(self) -> El {
        let (t, norm) = (self.t, self.norm as f32);
        let args = FaceArgs {
            style: self.style,
            polarity: self.polarity,
            arc: self.arc,
            modulation: self.modulation,
            mod_reach: self.mod_reach,
            glyph: self.glyph,
            norm,
            hover: if self.disabled { 0.0 } else { self.hover },
            press: if self.disabled { 0.0 } else { self.press },
            focus: !self.disabled && self.focus,
            ticks: self.ticks,
            ring: self.ring_color,
        };
        let pal = resolve_face(t, &args);
        let fkey = face_key(t, &args, &pal);
        let caption_mode = self.captions.unwrap_or(if !self.style.captions {
            KnobCaptions::None
        } else if self.style.readout_above {
            KnobCaptions::BelowReadoutTop
        } else {
            KnobCaptions::Below
        });
        let needs_label = matches!(
            caption_mode,
            KnobCaptions::Below
                | KnobCaptions::BelowReadoutTop
                | KnobCaptions::Split
                | KnobCaptions::InlineRight
        );
        let needs_text = caption_mode != KnobCaptions::None;
        let show_pill = !self.disabled
            && self.value_pill != KnobValuePill::Off
            && (self.hover > 0.0 || self.press > 0.0 || self.hovered || self.active);
        let label = needs_label.then(|| self.v.label());
        let text = needs_text.then(|| self.v.text());
        let pill = show_pill.then(|| {
            let pill_text = text.as_ref().map_or_else(|| self.v.text(), Clone::clone);
            (self.value_pill, pill_text, value_pill_surface(t))
        });
        let caption_surf =
            (caption_mode == KnobCaptions::Below && !t.chrome.hairline()).then(|| {
                let mut cs = plane::surface(
                    t,
                    Role::Group,
                    Role::Canvas,
                    Emphasis::Tonal,
                    State::NONE,
                    0.0,
                    0.0,
                );
                cs.fill = Some(t.tone(Tone::Field));
                cs.radius = t.radius.control;
                cs
            });
        if self.a11y {
            let a11y_label = label.clone().unwrap_or_else(|| self.v.label());
            let a11y_text = text
                .clone()
                .or_else(|| pill.as_ref().map(|(_, s, _)| s.clone()))
                .unwrap_or_else(|| self.v.text());
            return build_knob(
                t,
                &args,
                &pal,
                self.fill,
                self.size,
                self.disabled,
                fkey,
                self.id,
                caption_mode,
                label,
                text,
                self.reserve_readout,
                caption_surf,
                pill,
                Some((a11y_label, a11y_text)),
            );
        }
        let slot = CanvasKey::new(0x4d4b_6e6f).of(&self.id).finish();
        let mut k = CanvasKey::new(0x4d4b_6e6f)
            .u64(fkey)
            .u64(slot)
            .bool(self.fill)
            .bool(self.disabled)
            .u64(caption_mode as u64)
            .f32(t.space.xxs)
            .f32(t.space.xs)
            .f32(t.space.s)
            .f32(t.space.hair);
        if !self.fill {
            k = k.f32(self.size.unwrap_or(t.size.knob));
        }
        if needs_label || needs_text {
            k = k
                .u64(1)
                .f32(t.text.caption)
                .color(t.tone(Tone::Dim))
                .color(t.tone(Tone::Ink))
                .font(t.fonts.get(Face::Body))
                .font(t.fonts.get(Face::Mono));
            if let Some(ref l) = label {
                k = k.u64(1).str(l);
            } else {
                k = k.u64(0);
            }
            if let Some(ref txt) = text {
                k = k.u64(1).str(txt);
            } else {
                k = k.u64(0);
            }
            if let Some(ref sample) = self.reserve_readout {
                k = k.u64(1).str(sample.as_ref());
            } else {
                k = k.u64(0);
            }
            k = match &caption_surf {
                Some(cs) => plane::key(k.u64(1), cs),
                None => k.u64(0),
            };
        } else {
            k = k.u64(0);
        }
        k = match &pill {
            Some((placement, pill_text, pill_surf)) => plane::key(
                k.u64(1)
                    .u64(*placement as u64)
                    .str(pill_text)
                    .f32(t.text.caption)
                    .color(t.tone(Tone::Ink))
                    .font(t.fonts.get(Face::Mono)),
                pill_surf,
            ),
            None => k.u64(0),
        };
        let (fill, size, disabled, id, reserve_readout) = (
            self.fill,
            self.size,
            self.disabled,
            self.id,
            self.reserve_readout,
        );
        self.memo.memo(slot, k.finish(), move || {
            build_knob(
                t,
                &args,
                &pal,
                fill,
                size,
                disabled,
                fkey,
                id,
                caption_mode,
                label,
                text,
                reserve_readout,
                caption_surf,
                pill,
                None,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::Rect;
    use morf::theme::Look;
    use morf_kit::testing::{Bench, Recorder, pixel};

    fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
    }

    fn luma(px: [u8; 4]) -> f32 {
        0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2])
    }

    #[test]
    fn machined_style_anatomy_draws_cleanly_across_sizes_and_themes() {
        let mut light = Tokens::studio();
        light.color = morf_kit::Palette::from_look(Look::PaperLight);
        let themes = [
            ("graphite", Tokens::graphite()),
            ("studio", Tokens::studio()),
            ("light", light),
        ];
        for (name, t) in themes {
            for side in [8.0_f32, 28.0, 44.0, 120.0] {
                for (polarity, norm) in [
                    (Polarity::Unipolar, 0.5),
                    (Polarity::Bipolar, 0.5),
                    (Polarity::Bipolar, 0.72),
                    (Polarity::Bipolar, 0.0),
                ] {
                    let args = FaceArgs {
                        style: KnobStyle::machined(),
                        polarity,
                        arc: KnobArc::Standard,
                        modulation: None,
                        mod_reach: None,
                        glyph: None,
                        norm,
                        hover: 0.0,
                        press: 0.0,
                        focus: false,
                        ticks: Ticks::NONE,
                        ring: None,
                    };
                    let pal = resolve_face(&t, &args);
                    assert!(
                        pal.machined.is_some(),
                        "{name}: machined palette must resolve"
                    );
                    let key = face_key(&t, &args, &pal);
                    let el = face(&t, &args, &pal, key);
                    let morf::dsl::ElKind::Canvas(morf::dsl::CanvasContent::Keyed(_, cb)) = el.kind
                    else {
                        panic!("knob face must carry a keyed vector canvas");
                    };
                    let cmds = (cb.0)(Rect::new(0.0, 0.0, side, side));
                    assert!(
                        cmds.len() >= 6,
                        "{name}@{side}px ({polarity:?} {norm}): expected >= 6 vector draw commands (track, arc/tick, shadow, cap, sheen, rim, pointer), got {}",
                        cmds.len()
                    );
                }
            }
        }
    }

    #[test]
    fn machined_face_key_hashes_style_theme_hover_and_custom_cap() {
        let dark = Tokens::graphite();
        let mut light = Tokens::studio();
        light.color = morf_kit::Palette::from_look(Look::PaperLight);

        let base = FaceArgs {
            style: KnobStyle::machined(),
            polarity: Polarity::Unipolar,
            arc: KnobArc::Standard,
            modulation: None,
            mod_reach: None,
            glyph: None,
            norm: 0.5,
            hover: 0.0,
            press: 0.0,
            focus: false,
            ticks: Ticks::NONE,
            ring: None,
        };
        let k_base = face_key(&dark, &base, &resolve_face(&dark, &base));
        let k_studio = face_key(
            &dark,
            &FaceArgs {
                style: KnobStyle::studio(),
                ..base
            },
            &resolve_face(
                &dark,
                &FaceArgs {
                    style: KnobStyle::studio(),
                    ..base
                },
            ),
        );
        let k_hover = face_key(
            &dark,
            &FaceArgs { hover: 1.0, ..base },
            &resolve_face(&dark, &FaceArgs { hover: 1.0, ..base }),
        );
        let k_light = face_key(&light, &base, &resolve_face(&light, &base));
        let dark_cap_args = FaceArgs {
            ring: Some(Color::from_hex(0x181A1E)),
            ..base
        };
        let dark_cap_pal = resolve_face(&dark, &dark_cap_args);
        assert!(
            dark_cap_pal
                .machined
                .and_then(|m| m.pointer_backing)
                .is_some(),
            "dark custom cap must enable etched pointer backing for luminance-aware contrast"
        );
        let k_custom = face_key(&dark, &dark_cap_args, &dark_cap_pal);

        assert_ne!(
            k_base, k_studio,
            "Machined body tag must differ from Studio"
        );
        assert_ne!(k_base, k_hover, "hover change must invalidate face key");
        assert_ne!(k_base, k_light, "theme change must invalidate face key");
        assert_ne!(
            k_base, k_custom,
            "custom cap color must invalidate face key"
        );
    }

    #[test]
    fn machined_pixels_show_distinct_ring_moat_cap_pointer_and_bipolar_center_tick() {
        let t = Tokens::graphite();
        let mut b = Bench::new((160.0, 160.0));
        let mut build = |_: &mut morf::Ui| {
            let k = knob_face(&t, 0.5)
                .style(KnobStyle::machined())
                .polarity(Polarity::Bipolar)
                .size(120.0);
            row([k.el().id("mk")])
                .pad(20.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("mk");
        let px = b.render(2.0);
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.5;

        // 12 o'clock on the outer ring: crisp bipolar zero center tick in accent tone.
        let p_tick = on_sweep(c, rad * 0.865, 0.5);
        // 3 o'clock on the outer ring: unfilled track.
        let p_track = on_sweep(c, rad * 0.865, 0.833);
        // 3 o'clock inside the recessed moat (r = 0.715 R).
        let p_moat = on_sweep(c, rad * 0.715, 0.833);
        // 3 o'clock on the matte machined cap (r = 0.35 R).
        let p_cap = on_sweep(c, rad * 0.35, 0.833);
        // 12 o'clock along the dark recessed pointer groove (r = 0.42 R).
        let p_ptr = on_sweep(c, rad * 0.42, 0.5);

        let c_tick = pixel(&px, p_tick.x * 2.0, p_tick.y * 2.0);
        let c_track = pixel(&px, p_track.x * 2.0, p_track.y * 2.0);
        let c_moat = pixel(&px, p_moat.x * 2.0, p_moat.y * 2.0);
        let c_cap = pixel(&px, p_cap.x * 2.0, p_cap.y * 2.0);
        let c_ptr = pixel(&px, p_ptr.x * 2.0, p_ptr.y * 2.0);

        assert!(
            luma(c_tick) > luma(c_track) + 35.0,
            "bipolar center tick must stand out brightly over track: tick={c_tick:?} track={c_track:?}"
        );
        assert!(
            luma(c_cap) > luma(c_moat) + 50.0,
            "matte machined cap must lift cleanly above dark moat: cap={c_cap:?} moat={c_moat:?}"
        );
        assert!(
            luma(c_track) > luma(c_moat) + 25.0,
            "outer ring track must stay distinct from recessed moat: track={c_track:?} moat={c_moat:?}"
        );
        assert!(
            luma(c_cap) > luma(c_ptr) + 55.0,
            "dark recessed pointer groove must contrast sharply against matte cap: cap={c_cap:?} ptr={c_ptr:?}"
        );
    }

    #[test]
    fn readout_above_orders_readout_before_label_and_preserves_default_order() {
        let t = Tokens::graphite();
        let build_order = |readout_above: bool| {
            let mut v = Recorder::new("vol", 0.5);
            let mut ui = morf::Ui::new(Look::StudioDark);
            ui.set_accessibility(true);
            let el = knob(&mut ui, &t, &mut v)
                .style(KnobStyle {
                    readout_above,
                    ..KnobStyle::machined()
                })
                .el();
            assert_eq!(
                el.children.len(),
                3,
                "captions must emit [face, first, second]"
            );
            let text_of = |child: &El| match &child.kind {
                morf::dsl::ElKind::Text(s) => s.as_str().to_owned(),
                other => panic!("expected caption text node, got {other:?}"),
            };
            (text_of(&el.children[1]), text_of(&el.children[2]))
        };

        let (above_1, above_2) = build_order(true);
        assert_eq!(
            above_1, "0.50",
            "readout_above=true must put value readout first"
        );
        assert_eq!(above_2, "vol", "readout_above=true must put label second");

        let (def_1, def_2) = build_order(false);
        assert_eq!(def_1, "vol", "readout_above=false must keep label first");
        assert_eq!(
            def_2, "0.50",
            "readout_above=false must keep value readout second"
        );

        // Memoized knob elements must invalidate their cache and re-render when `readout_above` flips.
        let mut t_fonts = t;
        morf_kit_data::studio_fonts::apply_studio_fonts(&mut t_fonts);
        let mut v = Recorder::new("vol", 0.5);
        let mut b = Bench::new((120.0, 120.0));
        let mut render_mode = |readout_above: bool| {
            let mut build = |ui: &mut morf::Ui| {
                row([knob(ui, &t_fonts, &mut v)
                    .style(KnobStyle {
                        readout_above,
                        ..KnobStyle::machined()
                    })
                    .el()])
                .pad(12.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t_fonts.tone(Tone::Canvas))
            };
            b.frame(Default::default(), &mut build);
            b.render(1.0)
        };
        let px_above = render_mode(true);
        let px_below = render_mode(false);
        assert_ne!(
            px_above.data(),
            px_below.data(),
            "flipping readout_above on a memoized knob must invalidate cache and change pixels"
        );
    }

    #[test]
    fn knob_face_ticks_render_on_machined_and_floating_bodies() {
        let landmarks = [0.25_f32, 0.5];
        let marks = [0.0, 0.25, 0.5, 0.75, 1.0];
        let dense_over_max: Vec<f32> = (0..=MAX_TICKS)
            .map(|i| i as f32 / MAX_TICKS as f32)
            .collect();

        for (name, t, style) in [
            ("machined", Tokens::graphite(), KnobStyle::machined()),
            ("floating", Tokens::studio(), KnobStyle::studio()),
        ] {
            let render = |norm: f32, ticks: Option<(&[f32], bool)>, hover: f32| {
                let mut b = Bench::new((140.0, 140.0));
                let mut build = |_: &mut morf::Ui| {
                    let mut k = knob_face(&t, norm).style(style).hover(hover).size(100.0);
                    if let Some((at, active)) = ticks {
                        k = k.ticks(at, active);
                    }
                    row([k.el().id("tk")])
                        .pad(20.0)
                        .w(Len::Fill)
                        .h(Len::Fill)
                        .fill(t.tone(Tone::Canvas))
                };
                b.frame(Default::default(), &mut build);
                (b.rect("tk"), b.render(2.0))
            };

            let (r, px_plain) = render(0.75, None, 0.0);
            let (_, px_landmarks) = render(0.75, Some((&landmarks, false)), 0.0);
            let (_, px_rest_many) = render(0.75, Some((&marks, false)), 0.0);
            let (_, px_hover_many) = render(0.75, Some((&marks, false)), 1.0);
            let (_, px_active) = render(0.75, Some((&marks, true)), 0.0);
            let (_, px_dense) = render(0.75, Some((&dense_over_max, true)), 0.0);

            let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
            let rad = r.w.min(r.h) * 0.5;
            let (tick_r, _) = ring_dot_geometry(style, rad, rad * style.ring, rad * style.width);

            // 1. Lit inlaid dot at 0.5 (inside filled arc 0..0.75) inverts to dark track colour
            //    with >= 40 luma contrast against the bright arc.
            let p_lit = on_sweep(c, tick_r, 0.5);
            let plain_lit = pixel(&px_plain, p_lit.x * 2.0, p_lit.y * 2.0);
            let landmark_lit = pixel(&px_landmarks, p_lit.x * 2.0, p_lit.y * 2.0);
            let rest_many_lit = pixel(&px_rest_many, p_lit.x * 2.0, p_lit.y * 2.0);
            let hover_many_lit = pixel(&px_hover_many, p_lit.x * 2.0, p_lit.y * 2.0);
            let active_lit = pixel(&px_active, p_lit.x * 2.0, p_lit.y * 2.0);
            let dense_lit = pixel(&px_dense, p_lit.x * 2.0, p_lit.y * 2.0);

            assert!(
                luma(plain_lit) - luma(active_lit) >= 40.0,
                "{name}: lit active inlaid dot must contrast >= 40 luma against filled arc: active={active_lit:?} plain={plain_lit:?}"
            );
            assert!(
                !near(landmark_lit, plain_lit, 12),
                "{name}: 1-2 resting landmarks must render visibly inside ring: landmark={landmark_lit:?} plain={plain_lit:?}"
            );
            assert_eq!(
                rest_many_lit, plain_lit,
                "{name}: >2 resting detents must stay hidden at rest until hover/drag/snap"
            );
            assert!(
                !near(hover_many_lit, plain_lit, 12),
                "{name}: >2 detents must reveal cleanly on hover: hover={hover_many_lit:?} plain={plain_lit:?}"
            );
            assert!(
                !near(dense_lit, plain_lit, 20),
                "{name}: > MAX_TICKS ({MAX_TICKS}) ticks must decimate cleanly instead of dropping to none"
            );

            // 2. Unlit inlaid dot at 0.5 (when norm = 0.20, so 0.5 sits on unfilled track)
            //    inverts to bright arc colour with >= 40 luma contrast against the unfilled track.
            let (_, px_unlit_plain) = render(0.20, None, 0.0);
            let (_, px_unlit_active) = render(0.20, Some((&marks, true)), 0.0);
            let unlit_plain = pixel(&px_unlit_plain, p_lit.x * 2.0, p_lit.y * 2.0);
            let unlit_active = pixel(&px_unlit_active, p_lit.x * 2.0, p_lit.y * 2.0);
            assert!(
                luma(unlit_active) - luma(unlit_plain) >= 40.0,
                "{name}: unlit active inlaid dot must contrast >= 40 luma against unfilled track: active={unlit_active:?} plain={unlit_plain:?}"
            );

            // 3. Rim hygiene: pixels strictly outside the rest track's outer edge must be 100%
            //    identical with vs without ticks (zero sawtooth rim protrusion).
            let outer_edge = rad * (style.ring + style.width * 0.5) + 1.0;
            if outer_edge < rad {
                for &at in &[0.0_f32, 0.25, 0.5, 0.75, 1.0] {
                    let p_rim = on_sweep(c, outer_edge, at);
                    assert_eq!(
                        pixel(&px_active, p_rim.x * 2.0, p_rim.y * 2.0),
                        pixel(&px_plain, p_rim.x * 2.0, p_rim.y * 2.0),
                        "{name}: ticks must never protrude beyond outer track rim at {at}"
                    );
                }
            }
        }
    }

    #[test]
    fn tick_decimation_is_symmetric_preserves_center_and_never_drops_above_max_ticks() {
        // 1. 49 stops (e.g. +-24 st) and > MAX_TICKS (65, 129) collect cleanly without dropping.
        for count in [21usize, 25, 33, 49, 64, 65, 129] {
            let input: Vec<f32> = (0..count).map(|i| i as f32 / (count - 1) as f32).collect();
            let (buf, len) = collect_ticks(&input);
            let slice = &buf[..usize::from(len)];
            assert!(
                !slice.is_empty() && slice.len() <= MAX_TICKS,
                "count={count}: got len {}",
                slice.len()
            );
            if count % 2 == 1 {
                assert!(
                    slice.iter().any(|&v| (v - 0.5).abs() <= 1e-3),
                    "count={count}: must preserve 0.5 center: {slice:?}"
                );
            }
            assert!(
                (slice[0] - 0.0).abs() <= 1e-3 && (slice[slice.len() - 1] - 1.0).abs() <= 1e-3,
                "count={count}: must preserve endpoints: {slice:?}"
            );
            for i in 0..slice.len() {
                let mirror = 1.0 - slice[slice.len() - 1 - i];
                assert!(
                    (slice[i] - mirror).abs() <= 1e-3,
                    "count={count}: asymmetric at idx {i}: {slice:?}"
                );
            }
        }

        // 2. Uniform stride decimation enforces min_step while preserving symmetry and 0.5.
        for (count, min_step) in [
            (25usize, 6.0 / 100.0),
            (33, 6.0 / 80.0),
            (49, 4.5 / 84.8),
            (49, 4.5 / 150.8),
        ] {
            let input: Vec<f32> = (0..count).map(|i| i as f32 / (count - 1) as f32).collect();
            let mut out = [0.0_f32; MAX_TICKS];
            let len = decimate_ticks(&input, min_step, &mut out);
            let kept = &out[..len];
            assert!(kept.len() >= 3, "count={count} min_step={min_step}");
            assert!(
                kept.iter().any(|&v| (v - 0.5).abs() <= 1e-3),
                "must preserve 0.5 center: {kept:?}"
            );
            for w in kept.windows(2) {
                assert!(
                    w[1] - w[0] >= min_step - 1e-4,
                    "gap {} < min_step {min_step} in {kept:?}",
                    w[1] - w[0]
                );
            }
            for i in 0..kept.len() {
                let mirror = 1.0 - kept[kept.len() - 1 - i];
                assert!(
                    (kept[i] - mirror).abs() <= 1e-3,
                    "asymmetric decimation at idx {i}: {kept:?}"
                );
            }
        }

        // 3. Non-uniform powers-of-two grid keeps spaced upper stops instead of collapsing to 1.
        let pow2 = [
            0.0_f32, 0.001, 0.002, 0.004, 0.008, 0.016, 0.031, 0.0625, 0.125, 0.25, 0.5, 1.0,
        ];
        let mut out = [0.0_f32; MAX_TICKS];
        let len = decimate_ticks(&pow2, 0.06, &mut out);
        let kept = &out[..len];
        assert!(
            kept.contains(&0.25) && kept.contains(&0.5) && kept.contains(&1.0),
            "non-uniform grid must preserve spaced upper stops: {kept:?}"
        );
        assert!(kept.windows(2).all(|w| w[1] - w[0] >= 0.06 - 1e-4));
        // 4. Uncentered dense grid above MAX_TICKS (e.g. 128 points without 0.5) preserves 1.0.
        let uncentered_128: Vec<f32> = (0..128).map(|i| i as f32 / 127.0).collect();
        let (buf_128, len_128) = collect_ticks(&uncentered_128);
        let kept_128 = &buf_128[..usize::from(len_128)];
        assert!(len_128 <= MAX_TICKS as u8);
        assert_eq!(kept_128.first().copied(), Some(0.0));
        assert_eq!(
            kept_128.last().copied(),
            Some(1.0),
            "uncentered dense grid above MAX_TICKS must preserve trailing endpoint"
        );
    }

    #[test]
    fn knob_ticks_stay_stationary_on_hover_and_fade_at_bipolar_center_mark() {
        let t = Tokens::studio();
        let ticks_49: Vec<f32> = (0..49).map(|i| i as f32 / 48.0).collect();

        let extract_cmds =
            |style: KnobStyle, polarity: Polarity, hover: f32, ticks: &[f32], active: bool| {
                let args = FaceArgs {
                    style,
                    polarity,
                    arc: KnobArc::Standard,
                    modulation: None,
                    mod_reach: None,
                    glyph: None,
                    norm: 0.65,
                    hover,
                    press: 0.0,
                    focus: false,
                    ticks: Ticks::new(ticks, active),
                    ring: None,
                };
                let pal = resolve_face(&t, &args);
                let key = face_key(&t, &args, &pal);
                let el = face(&t, &args, &pal, key);
                let morf::dsl::ElKind::Canvas(morf::dsl::CanvasContent::Keyed(_, cb)) = el.kind
                else {
                    panic!("expected keyed canvas");
                };
                (cb.0)(Rect::new(0.0, 0.0, 64.0, 64.0))
            };

        // 1. Inlaid dot count and geometry stay identical across hover = 0.0 vs hover = 1.0
        //    (33 and 49 stops both decimate cleanly to the exact same density at 64 px).
        let ticks_33: Vec<f32> = (0..33).map(|i| i as f32 / 32.0).collect();
        for style in [KnobStyle::machined(), KnobStyle::studio()] {
            let base_0 = extract_cmds(style, Polarity::Unipolar, 0.0, &[], false).len();
            let with_0 = extract_cmds(style, Polarity::Unipolar, 0.0, &ticks_49, true);
            let with_33 = extract_cmds(style, Polarity::Unipolar, 0.0, &ticks_33, true);
            let base_1 = extract_cmds(style, Polarity::Unipolar, 1.0, &[], false).len();
            let with_1 = extract_cmds(style, Polarity::Unipolar, 1.0, &ticks_49, true);
            let dot_cmds_0 = &with_0[base_0..];
            let dot_cmds_33 = &with_33[base_0..];
            let dot_cmds_1 = &with_1[base_1..];
            assert!(
                dot_cmds_0.len() >= 13,
                "49 ticks must draw decimated inlaid dots, got {}",
                dot_cmds_0.len()
            );
            assert_eq!(
                dot_cmds_0.len(),
                dot_cmds_33.len(),
                "33-stop and 49-stop grids must resolve to identical density at 64 px"
            );
            assert_eq!(
                dot_cmds_0.len(),
                dot_cmds_1.len(),
                "hover must not pop inlaid dots in or out"
            );
            for (c0, c1) in dot_cmds_0.iter().zip(dot_cmds_1.iter()) {
                let (Draw::Fill { path: p0, .. }, Draw::Fill { path: p1, .. }) = (c0, c1) else {
                    panic!("expected Draw::Fill inlaid dot commands");
                };
                assert_eq!(p0, p1, "hover must not shift inlaid dot centres or radii");
            }
        }

        // 2. Bipolar Floating knob draws the unified 1.5px center mark and edge-fades the 0.5 dot.
        let uni_base = extract_cmds(KnobStyle::studio(), Polarity::Unipolar, 0.0, &[], false).len();
        let uni_ticks = extract_cmds(
            KnobStyle::studio(),
            Polarity::Unipolar,
            0.0,
            &[0.25, 0.5, 0.75],
            true,
        )
        .len()
            - uni_base;
        let bi_base = extract_cmds(KnobStyle::studio(), Polarity::Bipolar, 0.0, &[], false).len();
        let bi_ticks = extract_cmds(
            KnobStyle::studio(),
            Polarity::Bipolar,
            0.0,
            &[0.25, 0.5, 0.75],
            true,
        )
        .len()
            - bi_base;
        assert_eq!(uni_ticks, 3);
        assert_eq!(
            bi_ticks, 2,
            "bipolar Floating knob must edge-fade the 0.5 dot where the unified center mark sits"
        );
    }

    #[test]
    fn knob_captions_all_six_variants_lay_out_and_render_distinctly() {
        let mut t = Tokens::graphite();
        morf_kit_data::studio_fonts::apply_studio_fonts(&mut t);

        let measure = |mode: KnobCaptions| {
            let mut v = Recorder::new("Cutoff", 0.5);
            let mut b = Bench::new((220.0, 140.0));
            let mut build = |ui: &mut morf::Ui| {
                row([knob(ui, &t, &mut v).captions(mode).el()])
                    .pad(12.0)
                    .align(Align::Start)
                    .w(Len::Fill)
                    .h(Len::Fill)
                    .fill(t.tone(Tone::Canvas))
            };
            b.frame(Default::default(), &mut build);
            (b.rect("Cutoff"), b.render(1.0).data().to_vec())
        };

        let (r_below, px_below) = measure(KnobCaptions::Below);
        let (r_top, px_top) = measure(KnobCaptions::BelowReadoutTop);
        let (r_split, px_split) = measure(KnobCaptions::Split);
        let (r_inline, px_inline) = measure(KnobCaptions::InlineRight);
        let (r_inline_val, px_inline_val) = measure(KnobCaptions::InlineValueOnly);
        let (r_none, px_none) = measure(KnobCaptions::None);

        // None is a bare square dial of size t.size.knob.
        assert!((r_none.w - t.size.knob).abs() < 0.5 && (r_none.h - t.size.knob).abs() < 0.5);
        // Below and BelowReadoutTop stack vertically -> taller than bare dial.
        assert!(r_below.h > r_none.h + 10.0, "{r_below:?} vs {r_none:?}");
        assert!(r_top.h > r_none.h + 10.0, "{r_top:?} vs {r_none:?}");
        // Split puts label and readout side-by-side below the dial -> one caption row tall (shorter than stacked Below).
        assert!(r_split.w >= r_none.w, "{r_split:?} vs {r_none:?}");
        assert!(
            r_split.h > r_none.h && r_split.h < r_below.h,
            "{r_split:?} vs {r_below:?}"
        );
        // InlineRight and InlineValueOnly sit beside the dial -> wider than bare, dial-height.
        assert!(r_inline.w > r_none.w + 10.0, "{r_inline:?} vs {r_none:?}");
        assert!(
            r_inline_val.w > r_none.w + 5.0,
            "{r_inline_val:?} vs {r_none:?}"
        );
        assert!(r_inline.h < r_below.h, "{r_inline:?} vs {r_below:?}");
        assert!(
            r_inline_val.h <= r_none.h + 1.0,
            "{r_inline_val:?} vs {r_none:?}"
        );

        // Every variant must produce visually distinct pixels (and invalidate memo cache).
        let all_px = [
            ("Below", px_below),
            ("BelowReadoutTop", px_top),
            ("Split", px_split),
            ("InlineRight", px_inline),
            ("InlineValueOnly", px_inline_val),
            ("None", px_none),
        ];
        for i in 0..all_px.len() {
            for j in (i + 1)..all_px.len() {
                assert_ne!(
                    all_px[i].1, all_px[j].1,
                    "{} and {} rendered identical pixels",
                    all_px[i].0, all_px[j].0
                );
            }
        }
    }

    #[test]
    fn knob_size_ticks_ring_color_disabled_and_reserve_readout() {
        let mut t = Tokens::graphite();
        morf_kit_data::studio_fonts::apply_studio_fonts(&mut t);

        // 1. Explicit `.size(px)` overrides default knob diameter.
        let mut v = Recorder::new("sz", 0.4);
        let mut b = Bench::new((160.0, 160.0));
        let mut build = |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut v)
                .captions(KnobCaptions::None)
                .size(64.0)
                .el()])
            .pad(12.0)
            .align(Align::Start)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("sz");
        assert!(
            (r.w - 64.0).abs() < 0.5 && (r.h - 64.0).abs() < 0.5,
            "{r:?}"
        );

        // 2. `.ticks(...)` and `.ring_color(...)` change pixels and invalidate MemoToken.
        let render_cfg = |ticks: bool, ring: Option<Color>, disabled: bool| {
            let mut v = Recorder::new("cfg", 0.35);
            let mut b = Bench::new((120.0, 120.0));
            let marks = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
            let mut build = |ui: &mut morf::Ui| {
                let mut k = knob(ui, &t, &mut v)
                    .style(KnobStyle::machined())
                    .captions(KnobCaptions::None)
                    .size(72.0)
                    .disabled(disabled);
                if ticks {
                    k = k.ticks(&marks, true);
                }
                if let Some(c) = ring {
                    k = k.ring_color(c);
                }
                row([k.el()])
                    .pad(12.0)
                    .w(Len::Fill)
                    .h(Len::Fill)
                    .fill(t.tone(Tone::Canvas))
            };
            b.frame(Default::default(), &mut build);
            b.render(1.0).data().to_vec()
        };
        let px_plain = render_cfg(false, None, false);
        let px_ticks = render_cfg(true, None, false);
        let px_ring = render_cfg(false, Some(Color::from_hex(0xD84830)), false);
        let px_disabled = render_cfg(false, None, true);
        assert_ne!(px_plain, px_ticks, "Knob::ticks must render visibly");
        assert_ne!(
            px_plain, px_ring,
            "Knob::ring_color must override body colour"
        );
        assert_ne!(
            px_plain, px_disabled,
            "Knob::disabled must visually dim the knob"
        );

        // 3. `.disabled(true)` rejects pointer drags (value stays unchanged).
        let mut vd = Recorder::new("dis", 0.4);
        let mut h = morf_kit::testing::Host::new(&mut |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut vd).disabled(true).el()])
                .pad(20.0)
                .align(Align::Start)
        });
        let center = h.centre("dis");
        let mut build_dis = |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut vd).disabled(true).el()])
                .pad(20.0)
                .align(Align::Start)
        };
        h.press(center, &mut build_dis);
        h.go(
            morf::prelude::Vec2::new(center.x, center.y - 40.0),
            &mut build_dis,
        );
        h.release(
            morf::prelude::Vec2::new(center.x, center.y - 40.0),
            &mut build_dis,
        );
        drop(build_dis);
        assert!(
            (vd.norm - 0.4).abs() < 1e-9 && vd.calls.is_empty(),
            "disabled knob must ignore drags: norm={} calls={:?}",
            vd.norm,
            vd.calls
        );

        // 4. `.reserve_readout(...)` locks width across short and long values.
        let measure_readout = |val: f64| {
            let mut raw = val;
            let mut b = Bench::new((200.0, 120.0));
            let mut build = |ui: &mut morf::Ui| {
                let mut sv = morf_kit::ScalarValue::new("rv", &mut raw, -96.0..=12.0)
                    .label("Vol")
                    .unit(" dB");
                row([knob(ui, &t, &mut sv)
                    .captions(KnobCaptions::InlineValueOnly)
                    .reserve_readout("-96.00 dB")
                    .el()])
                .pad(12.0)
                .align(Align::Start)
            };
            b.frame(Default::default(), &mut build);
            b.rect("rv").w
        };
        let w0 = measure_readout(0.0);
        let w1 = measure_readout(-96.0);
        assert!(
            (w0 - w1).abs() < 0.5,
            "reserve_readout must lock knob width ({w0} vs {w1})"
        );
    }

    #[test]
    fn knob_memoizes_with_active_value_pill_preserves_tip_and_stretch_layout_and_matches_oracle() {
        let mut t = Tokens::studio();
        morf_kit_data::studio_fonts::apply_studio_fonts(&mut t);
        let mut v1 = Recorder::new("k1", 0.45);
        let mut v2 = Recorder::new("k2", 0.75);
        let root_is_memo = std::cell::Cell::new(false);

        let mut build = |ui: &mut morf::Ui| {
            let e1 = knob(ui, &t, &mut v1)
                .captions(KnobCaptions::None)
                .value_pill(KnobValuePill::Above)
                .el()
                .tip("Gain tip");
            root_is_memo.set(matches!(e1.kind, morf::dsl::ElKind::Memo(_, _)));
            let e2 = knob(ui, &t, &mut v2)
                .captions(KnobCaptions::None)
                .value_pill(KnobValuePill::Above)
                .el();
            // Align::Stretch parent proves hover pill causes zero layout jump!
            col([row([e1, e2]).gap(24.0).align(Align::Stretch)])
                .align(Align::Stretch)
                .pad(48.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Canvas))
        };

        let mut h = morf_kit::testing::Host::sized((260.0, 180.0), &mut build);
        let rect_idle = h.bench.rect("k1");
        let c1 = h.centre("k1");
        // Hover k1 and let hover settle to steady state (1.0) so MemoToken hits cleanly.
        h.go(c1, &mut build);
        h.wait(f64::from(t.motion.hover_s) + 0.25, &mut build);
        h.go(c1, &mut build);

        let rect_hover = h.bench.rect("k1");
        assert_eq!(
            rect_idle, rect_hover,
            "active value pill must not jump layout inside Align::Stretch parent"
        );
        assert!(
            h.bench.ui.rect("k1::value_pill").is_some(),
            "k1 pill must be mounted"
        );
        assert!(
            h.bench.ui.rect("k2::value_pill").is_none(),
            "k2 pill must not collide with k1 pill"
        );
        assert!(
            root_is_memo.get(),
            "knob root must stay memoized via MemoToken::memo even when show_pill is active"
        );
        // Chained `.tip("Gain tip")` stays attached on `k1` while hovered with active value pill.
        h.wait(1.0, &mut build);
        assert!(
            h.bench.ui.scene().commands.iter().any(
                |c| matches!(c, morf::PaintCmd::Text { text, .. } if text.as_str() == "Gain tip")
            ),
            "chained .tip() must remain attached when show_pill is active"
        );
        let warm_px = h.bench.render(1.0);

        // Fresh un-memoized oracle at the exact same settled hover state must render identical pixels.
        let mut vf1 = Recorder::new("k1", 0.45);
        let mut vf2 = Recorder::new("k2", 0.75);
        let mut build_fresh = |ui: &mut morf::Ui| {
            let e1 = knob(ui, &t, &mut vf1)
                .captions(KnobCaptions::None)
                .value_pill(KnobValuePill::Above)
                .el()
                .tip("Gain tip");
            let e2 = knob(ui, &t, &mut vf2)
                .captions(KnobCaptions::None)
                .value_pill(KnobValuePill::Above)
                .el();
            col([row([e1, e2]).gap(24.0).align(Align::Stretch)])
                .align(Align::Stretch)
                .pad(48.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Canvas))
        };
        let mut hf = morf_kit::testing::Host::sized((260.0, 180.0), &mut build_fresh);
        let cf1 = hf.centre("k1");
        hf.go(cf1, &mut build_fresh);
        hf.wait(f64::from(t.motion.hover_s) + 0.25, &mut build_fresh);
        hf.wait(1.0, &mut build_fresh);
        let fresh_px = hf.bench.render(1.0);

        assert_eq!(
            warm_px.data(),
            fresh_px.data(),
            "warm memoized knob with active value pill must match fresh oracle pixel-for-pixel"
        );
    }

    #[test]
    fn knob_with_disabled_cancels_open_drag_and_blocks_transition_frame() {
        let t = Tokens::graphite();
        let mut v = Recorder::new("kd", 0.4);
        let enabled = std::cell::Cell::new(true);
        let mut build = |ui: &mut morf::Ui| {
            let k = if enabled.get() {
                knob_with(ui, &t, &mut v, &DragValue::knob().no_wheel().enabled(true))
            } else {
                knob_disabled(ui, &t, &mut v)
            };
            row([k.el()]).pad(20.0).align(Align::Start)
        };
        let mut h = morf_kit::testing::Host::new(&mut build);
        let c = h.centre("kd");
        // Start an active drag and move the value up.
        h.press(c, &mut build);
        let moved = morf::prelude::Vec2::new(c.x, c.y - 30.0);
        h.go(moved, &mut build);
        assert!(h.bench.ui.active("kd"));

        // Disable mid-drag -> DragValue cancels and restores original 0.4 immediately on the
        // transition frame, and subsequent drags have no effect.
        enabled.set(false);
        h.go(morf::prelude::Vec2::new(c.x, c.y - 60.0), &mut build);
        h.release(morf::prelude::Vec2::new(c.x, c.y - 60.0), &mut build);
        drop(build);
        assert!(
            v.bracketed(),
            "mid-drag disable must close gesture bracket cleanly: {:?}",
            v.calls
        );
        assert!(
            (v.norm - 0.4).abs() < 1e-9,
            "mid-drag disable must cancel and restore anchor 0.4, got {}",
            v.norm
        );
    }

    #[test]
    fn knob_fill_works_across_all_six_caption_modes_and_ticks_sanitize_unsorted_nan() {
        let mut t = Tokens::graphite();
        morf_kit_data::studio_fonts::apply_studio_fonts(&mut t);

        // 1. `.fill()` across all 6 KnobCaptions variants produces non-zero face & renders pixels.
        for mode in [
            KnobCaptions::Below,
            KnobCaptions::BelowReadoutTop,
            KnobCaptions::Split,
            KnobCaptions::InlineRight,
            KnobCaptions::InlineValueOnly,
            KnobCaptions::None,
        ] {
            let mut v = Recorder::new("f", 0.6);
            let mut b = Bench::new((160.0, 96.0));
            let mut build = |ui: &mut morf::Ui| {
                row([knob(ui, &t, &mut v).captions(mode).fill().el()])
                    .w(140.0)
                    .h(80.0)
                    .fill(t.tone(Tone::Canvas))
            };
            b.frame(Default::default(), &mut build);
            let r = b.rect("f");
            assert!(
                r.w >= 100.0 && r.h >= 60.0,
                "{mode:?}: fill must occupy container ({r:?})"
            );
            // InlineRight & InlineValueOnly must draw a non-zero square dial canvas (pixels differ from solid Canvas).
            let px = b.render(1.0);
            let bg = pixel(&px, 155.0, 90.0);
            let has_dial_px =
                (4..76).any(|y| (4..76).any(|x| pixel(&px, x as f32, y as f32) != bg));
            assert!(
                has_dial_px,
                "{mode:?}: .fill() dial canvas must render non-zero geometry (not 0px height)"
            );
        }

        // 2. Ticks::new filters NaN/Inf, clamps out-of-range, and sorts unsorted input ascending.
        let sanitized = Ticks::new(&[0.75, f32::NAN, 1.5, -0.25, f32::INFINITY, 0.25], true);
        assert_eq!(sanitized.as_slice(), &[0.0, 0.25, 0.75, 1.0]);
        assert!(sanitized.active);

        // 3. `.captions(Below).readout_above(true)` flips to BelowReadoutTop; `.reserve_readout("")` is ignored.
        let mut v = Recorder::new("ord", 0.5);
        let mut ui = morf::Ui::new(Look::StudioDark);
        ui.set_accessibility(true);
        let el = knob(&mut ui, &t, &mut v)
            .style(KnobStyle::machined())
            .captions(KnobCaptions::Below)
            .readout_above(true)
            .reserve_readout("")
            .el();
        let text_of = |child: &El| match &child.kind {
            morf::dsl::ElKind::Text(s) => s.as_str().to_owned(),
            other => panic!("expected caption text node, got {other:?}"),
        };
        assert_eq!(
            (text_of(&el.children[1]), text_of(&el.children[2])),
            ("0.50".to_owned(), "ord".to_owned()),
            ".captions(Below).readout_above(true) must update caption order"
        );
    }

    #[test]
    fn flat_style_renders_matte_cap_contrast_pointer_ticks_and_bipolar_center_tick() {
        let style = KnobStyle::flat();
        assert_eq!(style.body, KnobBody::Solid);
        assert!(!style.gradient);
        assert_eq!(style.cap_shadow, 0.0);

        let t = Tokens::graphite();
        let marks = [0.0_f32, 0.25, 0.5, 0.75, 1.0];

        // 1. Bipolar at center (0.5): bright 12-o'clock center tick, lighter matte cap, crisp dark pointer.
        let mut b = Bench::new((160.0, 160.0));
        let mut build = |_: &mut morf::Ui| {
            let k = knob_face(&t, 0.5)
                .style(style)
                .polarity(Polarity::Bipolar)
                .size(120.0);
            row([k.el().id("fk")])
                .pad(20.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Overlay))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("fk");
        let px = b.render(2.0);
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.5;

        let c_bg = pixel(&px, 8.0, 8.0);
        let p_tick = on_sweep(c, rad * style.ring, 0.5);
        let p_track = on_sweep(c, rad * style.ring, 0.833);
        let p_cap = on_sweep(c, rad * 0.40, 0.833);
        let p_ptr = on_sweep(c, rad * 0.45, 0.5);

        let c_tick = pixel(&px, p_tick.x * 2.0, p_tick.y * 2.0);
        let c_track = pixel(&px, p_track.x * 2.0, p_track.y * 2.0);
        let c_cap = pixel(&px, p_cap.x * 2.0, p_cap.y * 2.0);
        let c_ptr = pixel(&px, p_ptr.x * 2.0, p_ptr.y * 2.0);

        assert!(
            luma(c_cap) > luma(c_bg) + 40.0,
            "flat matte cap must sit lighter than panel background: cap={c_cap:?} bg={c_bg:?}"
        );
        assert!(
            luma(c_cap) > luma(c_ptr) + 60.0,
            "flat pointer must contrast crisply against matte cap: cap={c_cap:?} ptr={c_ptr:?}"
        );
        assert!(
            luma(c_tick) > luma(c_track) + 35.0,
            "bipolar center tick must light up on Solid flat body: tick={c_tick:?} track={c_track:?}"
        );

        // 2. Snap ticks render visibly on both Solid (`flat`) and Outline (`graphite`) bodies
        //    (detent ticks <= 2 visible at rest; multi-stop ticks brighten when snapping live).
        let detent_mark = [0.5_f32];
        for (name, st, probe_r) in [
            ("solid_flat", KnobStyle::flat(), KnobStyle::flat().ring),
            (
                "outline_graphite",
                KnobStyle::graphite(),
                KnobStyle::graphite().ring,
            ),
        ] {
            let render = |ticks: Option<(&[f32], bool)>| {
                let mut b = Bench::new((140.0, 140.0));
                let mut build = |_: &mut morf::Ui| {
                    let mut k = knob_face(&t, 0.20).style(st).size(100.0);
                    if let Some((at, active)) = ticks {
                        k = k.ticks(at, active);
                    }
                    row([k.el().id("tk")])
                        .pad(20.0)
                        .w(Len::Fill)
                        .h(Len::Fill)
                        .fill(t.tone(Tone::Canvas))
                };
                b.frame(Default::default(), &mut build);
                (b.rect("tk"), b.render(2.0))
            };
            let (r, px_plain) = render(None);
            let (_, px_rest) = render(Some((&detent_mark, false)));
            let (_, px_active) = render(Some((&marks, true)));
            let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
            let rad = r.w.min(r.h) * 0.5;
            let p = on_sweep(c, rad * probe_r, 0.5);
            let plain = pixel(&px_plain, p.x * 2.0, p.y * 2.0);
            let rest = pixel(&px_rest, p.x * 2.0, p.y * 2.0);
            let active = pixel(&px_active, p.x * 2.0, p.y * 2.0);
            assert!(
                !near(rest, plain, 5),
                "{name}: resting detent dot must render on outer track: rest={rest:?} plain={plain:?}"
            );
            assert!(
                luma(active) > luma(rest) + 5.0 && !near(active, plain, 10),
                "{name}: active snap dot must draw brighter than resting dot: active={active:?} rest={rest:?} plain={plain:?}"
            );
        }
    }
}
