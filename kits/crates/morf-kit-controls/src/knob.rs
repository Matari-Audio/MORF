//! A rotary knob: a 270° track, unipolar or bipolar value arc, optional modulation arc, solid cap
//! or hollow donut body, and optional pointer. Every length is a share of the
//! face radius, so one style fits every knob size.

use morf::Id;
use morf::geometry::Point;
use morf::prelude::{A11y, Align, Color, Cursor, El, IntoEl, Len, Pin, XS, col, row};
use morf::raw::{CanvasKey, Draw, Join, MemoToken, Path, canvas_keyed};
use morf_kit::paint::{
    conic_sweep, conic_sweep_padded, disc, on_sweep, radial_stops, solid, stroke, sweep,
};
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{
    BorderPolicy, Face, Family, ModReach, ModSpan, Polarity, Tokens, Tone, Type, Value,
    drive_travel, ink_text,
};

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
    /// Central cap geometry (flat disc, shadowed floating cap, or hollow donut ring).
    pub body: KnobBody,
    /// Paint the active arc with a conical gradient fading from dim tail to bright head.
    pub gradient: bool,
    pub track: Tone,
    pub arc: Tone,
    pub face: Option<Tone>,
    pub pointer: Option<Pointer>,
    /// Name and value text under the face.
    pub captions: bool,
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

/// A knob bound to `v`. Drag diagonally/vertically over its throw; double-click for the default.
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
    modulation: Option<ModSpan>,
    mod_reach: Option<ModReach>,
    glyph: Option<DialGlyph>,
    value_pill: KnobValuePill,
    fill: bool,
}

impl std::fmt::Debug for Knob<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Knob")
            .field("id", &self.id)
            .field("norm", &self.norm)
            .field("style", &self.style)
            .field("polarity", &self.polarity)
            .field("modulation", &self.modulation)
            .field("glyph", &self.glyph)
            .field("value_pill", &self.value_pill)
            .finish_non_exhaustive()
    }
}

pub fn knob<'t, V: Value + 't>(ui: &mut morf::Ui, t: &'t Tokens, v: &'t mut V) -> Knob<'t> {
    let norm = drive_travel(ui, v, 160.0, true);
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
        modulation: None,
        mod_reach: None,
        glyph: None,
        value_pill: KnobValuePill::Off,
        fill: false,
    }
}

impl Knob<'_> {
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
            modulation: self.modulation,
            mod_reach: self.mod_reach,
            glyph: self.glyph,
            norm,
            hover: self.hover,
            press: self.press,
            focus: false,
            ticks: Ticks::NONE,
            ring: None,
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
            .radius(t.radius.pill)
            .cursor(Cursor::NsResize);
        if self.focus {
            // Capsule has no opaque fill; Ring::Inset avoids a solid focus-color rectangle behind it.
            el = plane::apply_ring(el, t, Ring::Inset);
        }
        el.a11y(a11y).focusable().id(self.id)
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

/// Builds a unified interactive hollow-ring capsule dial (`[ring, readout]`) bound to `v`,
/// returning `(capsule_el, hover_progress)` with [`morf_kit::hover`] and [`morf_kit::press`]
/// sampled once per frame.
#[deprecated(note = "use `knob(..).style(KnobStyle::hollow_ring()).glyph(..).capsule(..)`")]
pub fn dial_capsule<'t, V: Value + 't>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &'t mut V,
    glyph: DialGlyph,
    face_px: f32,
    readout: El,
) -> (El, f32) {
    let d = knob(ui, t, v).style(KnobStyle::hollow_ring()).glyph(glyph);
    let hov = d.hover();
    (d.capsule(face_px, readout), hov)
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
    /// Tick marks at the normalized snap positions `at` on a [`KnobBody::Donut`] ring: faint at
    /// rest, brighter while `active` (snapping live). More than [`MAX_TICKS`] draws none.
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

/// The most snap ticks a face draws; a denser grid draws none.
pub const MAX_TICKS: usize = 48;

/// Snap-increment tick marks on a [`KnobBody::Donut`] ring, at normalized positions.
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
        if at.len() > MAX_TICKS {
            return Self::NONE;
        }
        let Ok(len) = u8::try_from(at.len()) else {
            return Self::NONE;
        };
        let mut t = Self {
            len,
            active,
            ..Self::NONE
        };
        t.at[..at.len()].copy_from_slice(at);
        t
    }

    fn as_slice(&self) -> &[f32] {
        &self.at[..usize::from(self.len)]
    }
}

#[derive(Debug, Clone, Copy)]
struct FacePalette {
    track: Color,
    face: Option<Color>,
    rim: Option<Color>,
    arc: Color,
    ink: Color,
    glyph_c: Option<Color>,
    focus: Option<Color>,
    mark: Option<Color>,
    detent: Option<Color>,
    mod_c: Option<Color>,
    /// Resolved radial tick appearance on a [`KnobBody::Donut`] ring.
    notch: Option<Notch>,
}

/// Resolved snap-increment notch colour for a [`KnobBody::Donut`] ring.
#[derive(Debug, Clone, Copy)]
struct Notch {
    color: Color,
}

fn resolve_face(t: &Tokens, a: &FaceArgs) -> FacePalette {
    let s = a.style;
    let hollow = matches!(s.body, KnobBody::Hollow);
    let ink = t.tone(Tone::Ink);
    let arc = if a.hover == 0.0 {
        t.tone(s.arc)
    } else {
        t.tone(s.arc).mix(ink, a.hover * 0.25)
    };
    let track = if hollow {
        ink.with_alpha(0.038 + 0.024 * a.hover)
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
    FacePalette {
        track,
        face: a.ring.or_else(|| s.face.map(|f| t.tone(f))),
        rim,
        arc,
        ink,
        glyph_c,
        focus: a.focus.then(|| t.tone(t.chrome.focus_ring)),
        mark: s.pointer.map(|p| p.tone.map_or(arc, |c| t.tone(c))),
        detent: (a.polarity == Polarity::Bipolar).then(|| t.tone(Tone::Dim)),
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
        notch: (a.ticks.len > 0).then(|| {
            let color = if a.ticks.active {
                arc.mix(Color::from_hex(0xFFFFFF), 0.15)
            } else {
                t.tone(Tone::Well)
                    .mix(Color::from_hex(0x000000), 0.45)
                    .with_alpha(0.32)
            };
            Notch { color }
        }),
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
        .opt_color(p.notch.map(|n| n.color));
    let k = a
        .ticks
        .as_slice()
        .iter()
        .fold(k.u64(u64::from(a.ticks.len)), |k, &at| k.f32(at));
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
    let (norm, polarity, hover, press, glyph, ticks) =
        (a.norm, a.polarity, a.hover, a.press, a.glyph, a.ticks);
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
        let hollow = matches!(s.body, KnobBody::Hollow);
        let (track_ring, track_w) = if floating {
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
        let (lo, hi) = polarity.span(norm);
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
                KnobBody::Solid => out.push(Draw::fill(
                    disc(c, (ring_r - w / 2.0 - rad * s.inset).max(0.0)),
                    solid(fill),
                )),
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
                    // Flat radial hairline snap ticks across the donut ring.
                    if let Some(n) = p.notch {
                        let (r0, r1) = (rad * (dr - dw * 0.10), rad * (dr + dw * 0.28));
                        let pitch = (hair * 3.0) / (r1 * 1.5 * std::f32::consts::PI).max(1.0);
                        let mut last = f32::NEG_INFINITY;
                        for &at in ticks.as_slice() {
                            if at - last < pitch {
                                continue;
                            }
                            last = at;
                            let p0 = on_sweep(c, r0, at);
                            let p1 = on_sweep(c, r1, at);
                            out.push(Draw::stroke(
                                Path::polyline(&[p0, p1]),
                                solid(n.color),
                                stroke(hair, false),
                            ));
                        }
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

fn build_value_pill(t: &Tokens, id: Id, placement: KnobValuePill, text: String) -> Option<El> {
    let pin = match placement {
        KnobValuePill::Off => return None,
        KnobValuePill::Above => Pin::to(id).above().align_center().gap(t.space.xs),
        KnobValuePill::Below => Pin::to(id).below().align_center().gap(t.space.xs),
    };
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
    let label = ink_text(t, text, Type::Caption, Face::Mono, t.tone(Tone::Ink))
        .lines(1)
        .pass_through();
    let pill = row([label])
        .center()
        .pad((t.space.s, t.space.xxs.max(2.0)))
        .plane(morf_kit::PlaneRole::Overlay)
        .id(Id::of(&format!("{}::value_pill", id.as_str())))
        .pass_through()
        .pin(pin);
    Some(plane::apply(pill, &surf))
}

#[expect(clippy::too_many_arguments, reason = "internal memo builder")]
fn build_knob(
    t: &Tokens,
    args: &FaceArgs,
    pal: &FacePalette,
    fill: bool,
    fkey: u64,
    id: Id,
    captions: Option<(std::borrow::Cow<'static, str>, String)>,
    caption_surf: Option<plane::Surface>,
    value_pill: Option<(KnobValuePill, String)>,
    a11y: Option<(std::borrow::Cow<'static, str>, String)>,
) -> El {
    let face = face(t, args, pal, fkey);
    let face = if fill {
        face.w(Len::Pct(100.0)).grow(1.0).basis(0.0)
    } else {
        face.size(t.size.knob, t.size.knob)
    };
    let el = if let Some((label, text)) = captions {
        let val = ink_text(t, text, Type::Caption, Face::Mono, t.tone(Tone::Ink));
        let val = match caption_surf {
            Some(ref cs) => plane::apply(row([val]).center().pad((t.space.xs, t.space.hair)), cs),
            None => val,
        };
        col([
            face,
            ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)),
            val,
        ])
    } else {
        col([face])
    };
    let el = el.gap(t.space.xxs).align(Align::Center);
    let el = if fill {
        el.w(Len::Pct(100.0)).h(Len::Pct(100.0))
    } else {
        el
    };
    let el = match a11y {
        Some((label, text)) => el.a11y(A11y::new(label, "slider").value(text)),
        None => el,
    };
    let mut el = el.cursor(Cursor::NsResize).focusable().id(id);
    if let Some((placement, text)) = value_pill
        && let Some(pill) = build_value_pill(t, id, placement, text)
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
            modulation: self.modulation,
            mod_reach: self.mod_reach,
            glyph: self.glyph,
            norm,
            hover: self.hover,
            press: self.press,
            focus: self.focus,
            ticks: Ticks::NONE,
            ring: None,
        };
        let pal = resolve_face(t, &args);
        let fkey = face_key(t, &args, &pal);
        let captions = self.style.captions.then(|| (self.v.label(), self.v.text()));
        let show_pill = self.value_pill != KnobValuePill::Off
            && (self.hover > 0.0 || self.press > 0.0 || self.hovered || self.active);
        let pill = show_pill.then(|| {
            let text = captions
                .as_ref()
                .map_or_else(|| self.v.text(), |(_, s)| s.clone());
            (self.value_pill, text)
        });
        let caption_surf =
            (captions.is_some() && t.chrome.border_policy() != BorderPolicy::Hairline).then(|| {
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
        if self.a11y || show_pill {
            let a11y = self.a11y.then(|| {
                let label = captions
                    .as_ref()
                    .map_or_else(|| self.v.label(), |(l, _)| l.clone());
                let text = captions
                    .as_ref()
                    .map(|(_, s)| s.clone())
                    .or_else(|| pill.as_ref().map(|(_, s)| s.clone()))
                    .unwrap_or_else(|| self.v.text());
                (label, text)
            });
            return build_knob(
                t,
                &args,
                &pal,
                self.fill,
                fkey,
                self.id,
                captions,
                caption_surf,
                pill,
                a11y,
            );
        }
        let slot = CanvasKey::new(0x4d4b_6e6f).of(&self.id).finish();
        let mut k = CanvasKey::new(0x4d4b_6e6f)
            .u64(fkey)
            .u64(slot)
            .bool(self.fill)
            .f32(t.space.xxs);
        if !self.fill {
            k = k.f32(t.size.knob);
        }
        k = match &captions {
            Some((label, text)) => {
                let k = k
                    .u64(1)
                    .str(label)
                    .str(text)
                    .f32(t.text.caption)
                    .color(t.tone(Tone::Dim))
                    .color(t.tone(Tone::Ink))
                    .font(t.fonts.get(Face::Body))
                    .font(t.fonts.get(Face::Mono));
                match &caption_surf {
                    Some(cs) => plane::key(k.u64(1), cs).f32(t.space.xs).f32(t.space.hair),
                    None => k.u64(0),
                }
            }
            None => k.u64(0),
        };
        let (fill, id) = (self.fill, self.id);
        self.memo.memo(slot, k.finish(), move || {
            build_knob(
                t,
                &args,
                &pal,
                fill,
                fkey,
                id,
                captions,
                caption_surf,
                None,
                None,
            )
        })
    }
}
