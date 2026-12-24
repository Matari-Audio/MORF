//! Linear controls: a slider (unipolar or bipolar, optional modulation band, three cohesive
//! studio families), a fader (a grip riding over any content, such as a meter) and a drag value.

use std::borrow::Cow;

use morf::Id;
use morf::geometry::{Point, Rect};
use morf::prelude::{A11y, Align, Color, Cursor, El, IntoEl, Len, block, col, row, spacer, stack};
use morf::raw::{CanvasKey, Draw, MemoToken, Path, canvas_keyed};
use morf_kit::paint::{box_fade, disc, linear_fade, linear_stops, solid, stroke};
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{
    Axis, BorderPolicy, Face, Family, ModReach, ModSpan, Polarity, Tokens, Tone, Type, Value, at,
    drive, drive_travel, ink_text,
};

/// Fixed vertical pointer travel (px) for a full 0..=1 sweep of [`drag_value`],
/// matching `param_field` so compact numeric boxes never sweep end-to-end in 24 px.
const DRAG_VALUE_THROW_PX: f32 = 120.0;

/// How a [`slider`] is painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderStyle {
    pub axis: Axis,
    /// The rail's thickness as a share of the control's cross size.
    pub rail: f32,
    /// Rounded rail & thumb (`true` for Studio) vs sharp `0px`-radius bar (`false` for Graphite/Obsidian).
    pub round: bool,
    /// Linear-gradient fill along the active span (`Obsidian`) vs flat solid fill (`Studio`/`Graphite`).
    pub gradient: bool,
    /// Crisp bright leading-edge hairline at the active value edge (`Obsidian`).
    pub leading_edge: bool,
    pub fill: Tone,
    pub track: Tone,
    pub thumb: Option<Tone>,
}

impl SliderStyle {
    fn key(self, k: CanvasKey) -> CanvasKey {
        let Self {
            axis,
            rail,
            round,
            gradient,
            leading_edge,
            fill: _,
            track: _,
            thumb: _,
        } = self;
        k.u64(axis as u64)
            .f32(rail)
            .bool(round)
            .bool(gradient)
            .bool(leading_edge)
    }

    /// **Studio** slider: soft rounded recessed rail track + crisp circular/pill thumb.
    #[must_use]
    pub const fn studio() -> Self {
        Self {
            axis: Axis::Horizontal,
            rail: 0.28,
            round: true,
            gradient: false,
            leading_edge: false,
            fill: Tone::Accent,
            track: Tone::Well,
            thumb: Some(Tone::Ink),
        }
    }

    /// **Graphite** slider: purely flat `0px`-radius solid fill bar with crisp hairline edge, no gradient.
    #[must_use]
    pub const fn graphite() -> Self {
        Self {
            rail: 1.0,
            round: false,
            leading_edge: true,
            track: Tone::Well,
            thumb: None,
            ..Self::studio()
        }
    }

    /// **Obsidian** slider: sharp `0px`-radius bar with a linear-gradient active fill and a
    /// crisp bright leading-edge hairline.
    #[must_use]
    pub const fn obsidian() -> Self {
        Self {
            gradient: true,
            leading_edge: true,
            ..Self::graphite()
        }
    }

    /// Derives a slider style directly from orthogonal token properties (corner radius, gradient
    /// accent, and border policy) rather than matching a family enum.
    #[must_use]
    pub const fn from_tokens(t: &Tokens) -> Self {
        let round = t.radius.control > 0.0;
        let hairline = matches!(t.chrome.border_policy(), BorderPolicy::Hairline);
        Self {
            axis: Axis::Horizontal,
            rail: if round { 0.28 } else { 1.0 },
            round,
            gradient: t.chrome.gradient_accent,
            leading_edge: !round || hairline,
            fill: Tone::Accent,
            track: Tone::Well,
            thumb: if round { Some(Tone::Ink) } else { None },
        }
    }

    /// The canonical slider style for `family`.
    #[must_use]
    pub const fn for_family(family: Family) -> Self {
        match family {
            Family::Studio => Self::studio(),
            Family::Graphite => Self::graphite(),
            Family::Obsidian => Self::obsidian(),
        }
    }

    /// A thin rail, the accent fill and an ink thumb (alias for [`Self::studio`]).
    #[must_use]
    pub const fn rail() -> Self {
        Self::studio()
    }

    /// A full-height bar filled to the value, no thumb (alias for [`Self::graphite`]).
    #[must_use]
    pub const fn bar() -> Self {
        Self::graphite()
    }

    #[must_use]
    pub const fn vertical(mut self) -> Self {
        self.axis = Axis::Vertical;
        self
    }
}

impl Default for SliderStyle {
    fn default() -> Self {
        Self::studio()
    }
}

/// A slider bound to `v`: a press jumps to the pointer, a drag follows it.
#[derive(Debug, Clone)]
pub struct Slider<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
    style: SliderStyle,
    polarity: Polarity,
    modulation: Option<ModSpan>,
    mod_reach: Option<ModReach>,
}

pub fn slider<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> Slider<'t> {
    linear(ui, t, v, SliderStyle::from_tokens(t))
}

/// A vertical [`slider`].
pub fn vslider<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> Slider<'t> {
    linear(ui, t, v, SliderStyle::from_tokens(t).vertical())
}

fn linear<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &mut impl Value,
    style: SliderStyle,
) -> Slider<'t> {
    let norm = drive(ui, v, style.axis, true);
    let id = v.hit_id();
    let polarity = if v.bipolar() {
        Polarity::Bipolar
    } else {
        Polarity::Unipolar
    };
    Slider {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
        style,
        polarity,
        modulation: None,
        mod_reach: None,
    }
}

fn said(ui: &morf::Ui, v: &impl Value) -> Option<(Cow<'static, str>, String)> {
    ui.accessibility().then(|| (v.label(), v.text()))
}

fn said_as(el: El, said: Option<(Cow<'static, str>, String)>, role: &'static str) -> El {
    match said {
        Some((name, text)) => el.a11y(A11y::new(name, role).value(text)),
        None => el,
    }
}

impl Slider<'_> {
    /// The look; the axis stays the one the constructor drove.
    #[must_use]
    pub fn style(mut self, style: SliderStyle) -> Self {
        self.style = SliderStyle {
            axis: self.style.axis,
            ..style
        };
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
    /// Draws a secondary modulation bar from `norm` to `(norm + delta).clamp(0.0, 1.0)`.
    #[must_use]
    pub fn modulation(mut self, delta: f32) -> Self {
        self.modulation = Some(ModSpan::new(delta));
        self
    }
    #[must_use]
    pub fn mod_span(mut self, span: ModSpan) -> Self {
        self.modulation = Some(span);
        self
    }
    #[must_use]
    pub fn mod_reach(mut self, reach: ModReach) -> Self {
        self.mod_reach = Some(reach);
        self
    }
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

/// Standalone painted slider bar (no internal gesture driver), for design crates whose host
/// owns gesture routing, modulation assignment, or compact edge-slider thicknesses.
#[derive(Debug, Clone)]
pub struct SliderFace<'t> {
    t: &'t Tokens,
    args: RailArgs,
    thickness: Option<f32>,
}

/// Builds a standalone slider face at normalized position `norm` (`0..=1`) in `t`'s family style.
#[must_use]
pub fn slider_face(t: &Tokens, norm: f32) -> SliderFace<'_> {
    SliderFace {
        t,
        args: RailArgs {
            style: SliderStyle::from_tokens(t),
            polarity: Polarity::Unipolar,
            origin: None,
            modulation: None,
            mod_reach: None,
            norm: norm.clamp(0.0, 1.0),
            hover: 0.0,
            focus: false,
        },
        thickness: None,
    }
}

impl SliderFace<'_> {
    #[must_use]
    pub fn style(mut self, style: SliderStyle) -> Self {
        self.args.style = style;
        self
    }
    #[must_use]
    pub fn vertical(mut self) -> Self {
        self.args.style = self.args.style.vertical();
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
    /// Explicit fill origin in `0..=1` (e.g. an asymmetric signed range's zero point).
    #[must_use]
    pub fn origin(mut self, origin: f32) -> Self {
        self.args.origin = Some(origin.clamp(0.0, 1.0));
        self
    }
    #[must_use]
    pub fn hover(mut self, hover: f32) -> Self {
        self.args.hover = hover.clamp(0.0, 1.0);
        self
    }
    /// Draws the keyboard focus ring.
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
    #[must_use]
    pub fn thickness(mut self, px: f32) -> Self {
        self.thickness = Some(px);
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for SliderFace<'_> {
    fn into_el(self) -> El {
        let vertical = self.args.style.axis == Axis::Vertical;
        let pal = resolve_rail(self.t, &self.args);
        let key = rail_key(self.t, &self.args, &pal);
        let el = rail_canvas(self.t, self.args, pal, key);
        let cross = self.thickness.unwrap_or(self.t.size.control);
        if vertical {
            el.w(cross).h(Len::Fill)
        } else {
            el.w(Len::Fill).h(cross)
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct RailArgs {
    style: SliderStyle,
    polarity: Polarity,
    origin: Option<f32>,
    modulation: Option<ModSpan>,
    mod_reach: Option<ModReach>,
    norm: f32,
    hover: f32,
    focus: bool,
}

struct RailPalette {
    track: morf::prelude::Color,
    fill: morf::prelude::Color,
    thumb: Option<morf::prelude::Color>,
    border: Option<(morf::prelude::Color, f32)>,
    edge: Option<morf::prelude::Color>,
    detent: Option<morf::prelude::Color>,
    mod_c: Option<morf::prelude::Color>,
    focus: Option<morf::prelude::Color>,
}

fn resolve_rail(t: &Tokens, a: &RailArgs) -> RailPalette {
    let s = a.style;
    let fill = if a.hover == 0.0 {
        t.tone(s.fill)
    } else {
        t.tone(s.fill).mix(t.tone(Tone::Ink), a.hover * 0.2)
    };
    let border =
        (!s.round && t.chrome.border_policy() == BorderPolicy::Hairline && t.stroke.hairline > 0.0)
            .then(|| (t.tone(Tone::Hairline), t.stroke.hairline));
    RailPalette {
        track: t.tone(s.track),
        fill,
        thumb: s.thumb.map(|c| t.tone(c)),
        border,
        edge: s.leading_edge.then(|| t.tone(Tone::Ink)),
        detent: (a.polarity == Polarity::Bipolar || a.origin.is_some_and(|o| o > 0.01 && o < 0.99))
            .then(|| t.tone(Tone::Dim)),
        mod_c: a
            .mod_reach
            .map(|m| t.tone(m.tone.unwrap_or(t.chrome.mod_tone)))
            .or_else(|| {
                a.modulation
                    .map(|m| t.tone(m.tone.unwrap_or(t.chrome.mod_tone)))
            }),
        focus: a.focus.then(|| t.tone(t.chrome.focus_ring)),
    }
}

fn rail_key(t: &Tokens, a: &RailArgs, p: &RailPalette) -> u64 {
    let k = a
        .style
        .key(CanvasKey::new(0x7261_696c))
        .f32(a.norm)
        .u64(a.polarity as u64)
        .f32(t.stroke.hairline)
        .f32(t.stroke.regular)
        .f32(t.chrome.gradient_tail)
        .f32(t.chrome.focus_width)
        .f32(t.radius.control)
        .color(p.track)
        .color(p.fill)
        .opt_color(p.thumb)
        .opt_color(p.border.map(|(c, _)| c))
        .f32(p.border.map_or(0.0, |(_, w)| w))
        .opt_color(p.edge)
        .opt_color(p.detent)
        .opt_color(p.mod_c)
        .opt_color(p.focus);
    let k = a.origin.map_or_else(|| k.u64(0), |o| k.u64(1).f32(o));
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

fn span_rect(rail: Rect, vertical: bool, lo: f32, hi: f32) -> Rect {
    if vertical {
        Rect {
            y: rail.y + rail.h * (1.0 - hi),
            h: rail.h * (hi - lo),
            ..rail
        }
    } else {
        Rect {
            x: rail.x + rail.w * lo,
            w: rail.w * (hi - lo),
            ..rail
        }
    }
}

fn bar_path(q: Rect, round: bool, th: f32) -> Path {
    let mut p = Path::new();
    if round {
        p.rounded_rect(q, th / 2.0);
    } else {
        p.rect(q);
    }
    p
}

fn cross_line(rail: Rect, vertical: bool, frac: f32) -> Path {
    if vertical {
        let y = rail.y + rail.h * (1.0 - frac);
        Path::polyline(&[Point::new(rail.x, y), Point::new(rail.x + rail.w, y)])
    } else {
        let x = rail.x + rail.w * frac;
        Path::polyline(&[Point::new(x, rail.y), Point::new(x, rail.y + rail.h)])
    }
}

fn mod_band(rail: Rect, vertical: bool, s: SliderStyle, lo: f32, hi: f32) -> Rect {
    let mr = span_rect(rail, vertical, lo, hi);
    if s.rail < 0.8 {
        mr
    } else if vertical {
        Rect {
            x: mr.x + mr.w * 0.72,
            w: (mr.w * 0.28).max(2.0),
            ..mr
        }
    } else {
        Rect {
            y: mr.y,
            h: (mr.h * 0.26).max(2.0),
            ..mr
        }
    }
}

fn rail_canvas(t: &Tokens, a: RailArgs, p: RailPalette, key: u64) -> El {
    let s = a.style;
    let mod_span = a.modulation.and_then(|m| m.span(a.norm));
    let reach_info = a.mod_reach.and_then(|m| {
        let mc = p.mod_c?;
        Some((m.bounds(), m.live_span(a.norm), mc))
    });
    let (hair, regular, fw, field_r, tail_alpha) = (
        t.stroke.hairline,
        t.stroke.regular,
        t.chrome.focus_width,
        t.radius.control,
        t.chrome.gradient_tail.clamp(0.08, 0.9),
    );
    let vertical = s.axis == Axis::Vertical;
    let (norm, polarity, origin) = (a.norm, a.polarity, a.origin);
    canvas_keyed(key, move |r| {
        let cross = if vertical { r.w } else { r.h };
        let th = (cross * s.rail).max(1.0);
        let rail = if vertical {
            Rect {
                x: r.x + (r.w - th) / 2.0,
                y: r.y,
                w: th,
                h: r.h,
            }
        } else {
            Rect {
                x: r.x,
                y: r.y + (r.h - th) / 2.0,
                w: r.w,
                h: th,
            }
        };
        let mut out = vec![Draw::fill(bar_path(rail, s.round, th), solid(p.track))];
        let (lo, hi, is_neg, detent_at) = if let Some(o) = origin {
            let n = norm.clamp(0.0, 1.0);
            (o.min(n), o.max(n), n < o, o)
        } else {
            let (lo, hi) = polarity.span(norm);
            (lo, hi, polarity.is_negative(norm), 0.5)
        };
        let lit = span_rect(rail, vertical, lo, hi);
        if lit.w > 0.0 && lit.h > 0.0 {
            let paint = if s.gradient {
                let (a_pt, b_pt) = if vertical {
                    (Point::new(lit.x, lit.y + lit.h), Point::new(lit.x, lit.y))
                } else {
                    (Point::new(lit.x, lit.y), Point::new(lit.x + lit.w, lit.y))
                };
                let (tail_pt, head_pt) = if is_neg { (b_pt, a_pt) } else { (a_pt, b_pt) };
                linear_fade(tail_pt, head_pt, p.fill.with_alpha(tail_alpha), p.fill)
            } else {
                solid(p.fill)
            };
            out.push(Draw::fill(bar_path(lit, s.round, th), paint));
        }
        if let Some((bounds, live, mc)) = reach_info {
            if let Some((rlo, rhi)) = bounds {
                let band = mod_band(rail, vertical, s, rlo, rhi);
                if band.w > 0.0 && band.h > 0.0 {
                    let alpha = if live.is_some() { 0.42 } else { 0.78 };
                    out.push(Draw::fill(
                        bar_path(band, s.round, th),
                        solid(mc.with_alpha(alpha)),
                    ));
                }
            }
            if let Some(((llo, lhi), _)) = live {
                let band = mod_band(rail, vertical, s, llo, lhi);
                if band.w > 0.0 && band.h > 0.0 {
                    out.push(Draw::fill(bar_path(band, s.round, th), solid(mc)));
                }
            }
        } else if let (Some((mlo, mhi)), Some(mc)) = (mod_span, p.mod_c) {
            let band = mod_band(rail, vertical, s, mlo, mhi);
            if band.w > 0.0 && band.h > 0.0 {
                out.push(Draw::fill(bar_path(band, s.round, th), solid(mc)));
            }
        }
        if let Some(dim) = p.detent {
            out.push(Draw::stroke(
                cross_line(rail, vertical, detent_at),
                solid(dim.with_alpha(0.7)),
                stroke(hair, false),
            ));
        }
        if let Some(ink) = p.edge
            && hi - lo > 1e-4
        {
            out.push(Draw::stroke(
                cross_line(rail, vertical, norm),
                solid(ink),
                stroke(regular, false),
            ));
        }
        if let Some((bc, bw)) = p.border {
            out.push(Draw::stroke(
                bar_path(rail, false, 0.0),
                solid(bc),
                stroke(bw, false),
            ));
        }
        if let Some(ink) = p.thumb {
            let tr = (cross * 0.36).max(3.0);
            let c = if vertical {
                Point::new(
                    r.x + r.w / 2.0,
                    (rail.y + rail.h * (1.0 - norm)).clamp(rail.y + tr, rail.y + rail.h - tr),
                )
            } else {
                Point::new(
                    (rail.x + rail.w * norm).clamp(rail.x + tr, rail.x + rail.w - tr),
                    r.y + r.h / 2.0,
                )
            };
            out.push(Draw::fill(disc(c, tr), solid(ink)));
        }
        if let Some(fc) = p.focus {
            let half = fw * 0.5;
            let ring_r = Rect {
                x: r.x + half,
                y: r.y + half,
                w: (r.w - fw).max(0.0),
                h: (r.h - fw).max(0.0),
            };
            let rr = if s.round {
                let base_r = if s.rail >= 1.0 { cross * 0.5 } else { field_r };
                (base_r - half).max(0.0)
            } else {
                0.0
            };
            let mut p = Path::new();
            p.rounded_rect(ring_r, rr);
            out.push(Draw::stroke(p, solid(fc), stroke(fw, false)));
        }
        out
    })
}

fn rail(t: &Tokens, a: RailArgs, p: RailPalette, key: u64) -> El {
    let vertical = a.style.axis == Axis::Vertical;
    let el = rail_canvas(t, a, p, key);
    if vertical {
        el.w(t.size.control).h(Len::Fill)
    } else {
        el.w(Len::Fill).h(t.size.control)
    }
}

impl IntoEl for Slider<'_> {
    fn into_el(self) -> El {
        let (t, norm) = (self.t, self.norm as f32);
        let args = RailArgs {
            style: self.style,
            polarity: self.polarity,
            origin: None,
            modulation: self.modulation,
            mod_reach: self.mod_reach,
            norm,
            hover: self.hover,
            focus: self.focus,
        };
        let pal = resolve_rail(t, &args);
        let rkey = rail_key(t, &args, &pal);
        let cursor = if self.style.axis == Axis::Vertical {
            Cursor::NsResize
        } else {
            Cursor::EwResize
        };
        if self.said.is_some() {
            return said_as(rail(t, args, pal, rkey), self.said, "slider")
                .cursor(cursor)
                .focusable()
                .id(self.id);
        }
        let slot = CanvasKey::new(0x4d53_6c64).of(&self.id).finish();
        let key = CanvasKey::new(0x4d53_6c64)
            .u64(rkey)
            .u64(slot)
            .f32(t.size.control)
            .finish();
        let id = self.id;
        self.memo.memo(slot, key, move || {
            rail(t, args, pal, rkey).cursor(cursor).focusable().id(id)
        })
    }
}

/// How a [`fader`] grip is painted, and marks drawn across it (`(norm, tone)`).
#[derive(Debug, Clone, PartialEq)]
pub struct FaderStyle {
    pub thumb: Tone,
    pub outline: Tone,
    pub marks: Vec<(f64, Tone)>,
    /// Force sharp `0px`-radius square fader handles regardless of theme corner radius.
    pub square: bool,
    /// Dim and slightly desaturate the meter region above the fader handle.
    pub dim_above: bool,
}

impl Default for FaderStyle {
    fn default() -> Self {
        Self {
            thumb: Tone::Ink,
            outline: Tone::Canvas,
            marks: Vec::new(),
            square: false,
            dim_above: false,
        }
    }
}

/// A grip riding over `under` (a meter, a track): drag anywhere on it, double-click for the
/// default; `jump` moves it to the pressed point first.
#[derive(Debug, Clone)]
pub struct Fader<'t> {
    t: &'t Tokens,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    focus: bool,
    under: El,
    style: FaderStyle,
    w: Len,
}

pub fn fader<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &mut impl Value,
    under: El,
    jump: bool,
) -> Fader<'t> {
    let norm = drive(ui, v, Axis::Vertical, jump);
    Fader {
        said: said(ui, v),
        ..fader_at(ui, t, v.hit_id(), norm, under)
    }
}

/// A [`Fader`] at `norm` whose gesture runs elsewhere.
pub(crate) fn fader_at<'t>(
    ui: &morf::Ui,
    t: &'t Tokens,
    id: Id,
    norm: f64,
    under: El,
) -> Fader<'t> {
    Fader {
        t,
        said: None,
        id,
        norm,
        focus: ui.focus_visible(id),
        under,
        style: FaderStyle::default(),
        w: Len::Fill,
    }
}

impl Fader<'_> {
    #[must_use]
    pub fn style(mut self, style: FaderStyle) -> Self {
        self.style = style;
        self
    }
    #[must_use]
    pub fn w(mut self, w: impl Into<Len>) -> Self {
        self.w = w.into();
        self
    }
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Fader<'_> {
    fn into_el(self) -> El {
        let (t, s) = (self.t, &self.style);
        let round = !s.square && t.chrome.field.radius > 0.0;
        let pip_r = if round { t.size.thumb / 2.0 } else { 0.0 };
        let grip_r = if round {
            t.size.thumb / 2.0 + t.space.hair
        } else {
            0.0
        };
        let pip = if t.chrome.gradient_accent {
            let accent = t.tone(Tone::Accent);
            block(0.0, t.size.thumb)
                .grow(1.0)
                .radius(0.0)
                .fill(box_fade(90.0, accent.mix(t.tone(Tone::Well), 0.45), accent))
        } else {
            block(0.0, t.size.thumb)
                .grow(1.0)
                .radius(pip_r)
                .fill(t.tone(s.thumb))
        };
        let mut grip = row([pip])
            .pad(t.space.hair)
            .align(Align::Stretch)
            .radius(grip_r)
            .fill(t.tone(s.outline));
        if t.chrome.gradient_accent {
            grip = grip.stroke(t.tone(Tone::Accent).with_alpha(0.85), t.stroke.hairline);
        }
        let mut layers = vec![self.under];
        if s.dim_above && self.norm < 1.0 {
            let top = (1.0 - self.norm as f32).clamp(0.0, 1.0);
            let veil_color = t
                .tone(Tone::Well)
                .mix(t.tone(Tone::Dim), 0.14)
                .with_alpha(0.56);
            let veil = col([
                block(Len::Pct(100.0), Len::Pct(top * 100.0)).fill(veil_color),
                spacer(),
            ])
            .align(Align::Stretch)
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .pass_through();
            layers.push(veil);
        }
        layers.extend(s.marks.iter().map(|&(m, tone)| {
            at(
                1.0 - m as f32,
                block(Len::Pct(100.0), t.stroke.hairline).fill(t.tone(tone)),
            )
        }));
        layers.push(at(
            1.0 - self.norm as f32,
            grip.id(self.id.join("thumb")).pass_through(),
        ));
        if self.focus {
            layers.push(
                block(Len::Pct(100.0), Len::Pct(100.0))
                    .stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width)
                    .pass_through(),
            );
        }
        let el = stack(layers).w(self.w).h(Len::Pct(100.0));
        said_as(el, self.said, "slider")
            .cursor(Cursor::NsResize)
            .focusable()
            .id(self.id)
    }
}

/// A readout dragged up or down to change it.
#[derive(Debug, Clone)]
pub struct DragValue<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    name: Cow<'static, str>,
    text: String,
    norm: f32,
    hover: f32,
    focus: bool,
    label: bool,
    a11y: bool,
}

pub fn drag_value<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> DragValue<'t> {
    let norm = drive_travel(ui, v, DRAG_VALUE_THROW_PX, false) as f32;
    let id = v.hit_id();
    DragValue {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        name: v.label(),
        text: v.text(),
        norm: norm.clamp(0.0, 1.0),
        id,
        label: false,
        a11y: ui.accessibility(),
    }
}

impl DragValue<'_> {
    /// Show the value's name before it.
    #[must_use]
    pub fn labelled(mut self) -> Self {
        self.label = true;
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for DragValue<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let state = State::interactive(self.hover > 0.0, false, self.focus, false);
        let surf = plane::surface(
            t,
            Role::Field,
            Role::Canvas,
            Emphasis::Tonal,
            state,
            self.hover,
            0.0,
        );
        let build = move |name: Cow<'static, str>, text: String, a11y: bool| {
            let mut parts = Vec::new();
            let said = if a11y {
                if self.label {
                    parts.extend([
                        ink_text(t, name.clone(), Type::Label, Face::Body, surf.muted),
                        spacer(),
                    ]);
                }
                parts.push(ink_text(t, text.clone(), Type::Label, Face::Mono, surf.ink));
                Some((name, text))
            } else {
                if self.label {
                    parts.extend([
                        ink_text(t, name, Type::Label, Face::Body, surf.muted),
                        spacer(),
                    ]);
                }
                parts.push(ink_text(t, text, Type::Label, Face::Mono, surf.ink));
                None
            };
            let accent = t.tone(Tone::Accent);
            let bar_fill = if t.chrome.gradient_accent {
                box_fade(90.0, accent.mix(t.tone(Tone::Well), 0.62), accent)
            } else {
                accent.with_alpha(0.75).into()
            };
            let norm = self.norm.clamp(0.0, 1.0);
            let meter_line = if norm > 0.0 {
                row([
                    block(0.0, t.stroke.regular)
                        .basis(0.0)
                        .grow(norm)
                        .fill(bar_fill),
                    spacer().basis(0.0).grow(1.0 - norm),
                ])
                .w(Len::Fill)
                .align(Align::Stretch)
            } else {
                row([block(0.0, t.stroke.regular).basis(0.0).grow(1.0)])
                    .w(Len::Fill)
                    .align(Align::Stretch)
            };
            let content = row(parts)
                .gap(t.space.xs)
                .align(Align::Center)
                .pad((t.space.s, 0.0))
                .grow(1.0);
            let el = plane::apply(
                col([content, meter_line])
                    .align(Align::Stretch)
                    .h(t.size.control)
                    .clip(),
                &surf,
            );
            said_as(el, said, "slider")
                .cursor(Cursor::NsResize)
                .focusable()
                .id(self.id)
        };
        if self.a11y {
            return build(self.name, self.text, true);
        }
        let slot = CanvasKey::new(0x4d44_7261).of(&self.id).finish();
        let mut k = plane::key(CanvasKey::new(0x4d44_7261), &surf)
            .u64(slot)
            .bool(self.label)
            .f32(self.norm)
            .bool(t.chrome.gradient_accent)
            .color(t.tone(Tone::Accent))
            .color(t.tone(Tone::Well))
            .f32(t.stroke.regular)
            .str(&self.text)
            .f32(t.text.label)
            .font(t.fonts.get(Face::Mono))
            .f32(t.space.xs)
            .f32(t.space.s)
            .f32(t.size.control);
        if self.label {
            k = k.str(&self.name).font(t.fonts.get(Face::Body));
        }
        let (memo, name, text) = (self.memo, self.name, self.text);
        memo.memo(slot, k.finish(), move || build(name, text, false))
    }
}

fn poly(pts: &[Point]) -> Path {
    let mut p = Path::new();
    let Some(&first) = pts.first() else {
        return p;
    };
    p.move_to(first);
    for &pt in &pts[1..] {
        p.line_to(pt);
    }
    p.close();
    p
}

fn fill_rect(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.rect(Rect { x, y, w, h });
    p
}

// ------------------------------------------------------------------ wedge --

/// A horizontal right-triangle gain ramp slider (master volume wedge).
/// Press jumps to the pointer x, drag follows, double-click resets to the default, arrows step.
#[derive(Debug, Clone)]
pub struct Wedge<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
    split: Option<f32>,
    track: Tone,
    fill: Tone,
    over: Tone,
}

/// Builds a horizontal right-triangle gain ramp slider bound to `v`.
pub fn wedge<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> Wedge<'t> {
    let norm = drive(ui, v, Axis::Horizontal, true);
    let id = v.hit_id();
    Wedge {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
        split: None,
        track: Tone::Raised,
        fill: Tone::Accent,
        over: Tone::Accent,
    }
}

impl Wedge<'_> {
    /// Splits the active ramp colour above `norm` (e.g. `0.5` for 0 dB unity vs +dB boost).
    #[must_use]
    pub fn split(mut self, norm: f32) -> Self {
        self.split = Some(norm.clamp(0.0, 1.0));
        self
    }
    #[must_use]
    pub fn track(mut self, tone: Tone) -> Self {
        self.track = tone;
        self
    }
    #[must_use]
    pub fn fill_tone(mut self, tone: Tone) -> Self {
        self.fill = tone;
        self
    }
    #[must_use]
    pub fn over_tone(mut self, tone: Tone) -> Self {
        self.over = tone;
        self
    }
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Wedge<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let track_c = t.tone(Tone::Well).mix(t.tone(self.track), 0.55);
        let fill_c = t.tone(self.fill).mix(t.tone(Tone::Ink), self.hover * 0.16);
        let over_c = t
            .tone(self.over)
            .mix(t.tone(Tone::Ink), 0.12 + self.hover * 0.14);
        let split = self.split;
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let fw = t.chrome.focus_width;
        let ckey = CanvasKey::new(0x7765_6467)
            .f32(norm)
            .f32(self.hover)
            .u64(u64::from(split.is_some()))
            .f32(split.unwrap_or(0.0))
            .color(track_c)
            .color(fill_c)
            .color(over_c)
            .opt_color(focus_c)
            .f32(fw)
            .finish();
        let h_default = (t.size.control * 0.62).max(10.0);
        let build = |id: Id, said: Option<(Cow<'static, str>, String)>| {
            let el = canvas_keyed(ckey, move |b| {
                let (x, y, w, h) = (b.x, b.y, b.w, b.h);
                let bot = y + h;
                let trap = |a: f32, z: f32| {
                    let (ax, zx) = (x + a * w, x + z * w);
                    poly(&[
                        Point::new(ax, bot),
                        Point::new(zx, bot),
                        Point::new(zx, bot - h * z),
                        Point::new(ax, bot - h * a),
                    ])
                };
                let mut out = vec![Draw::fill(trap(0.0, 1.0), solid(track_c))];
                if norm > 1e-4 {
                    if let Some(sp) = split {
                        let lo = norm.min(sp);
                        if lo > 1e-4 {
                            out.push(Draw::fill(trap(0.0, lo), solid(fill_c)));
                        }
                        if norm > sp + 1e-4 {
                            out.push(Draw::fill(trap(sp, norm), solid(over_c)));
                        }
                    } else {
                        out.push(Draw::fill(trap(0.0, norm), solid(fill_c)));
                    }
                }
                if let Some(fc) = focus_c {
                    let half = fw * 0.5;
                    out.push(Draw::stroke(
                        fill_rect(x + half, y + half, (w - fw).max(0.0), (h - fw).max(0.0)),
                        solid(fc),
                        stroke(fw, false),
                    ));
                }
                out
            })
            .w(Len::Fill)
            .h(h_default);
            said_as(el, said, "slider")
                .cursor(Cursor::EwResize)
                .focusable()
                .id(id)
        };
        if self.said.is_some() {
            return build(self.id, self.said);
        }
        let slot = CanvasKey::new(0x4d57_6467).of(&self.id).finish();
        let mkey = CanvasKey::new(0x4d57_6467)
            .u64(slot)
            .u64(ckey)
            .f32(h_default)
            .finish();
        let id = self.id;
        self.memo.memo(slot, mkey, move || build(id, None))
    }
}

// ------------------------------------------------------------- pan_wedges --

/// Dual opposing center-out stereo pan triangles (mixer panner).
/// `v.norm()` is in `0..=1` (`0.5` = center, `0.0` = hard left, `1.0` = hard right).
#[derive(Debug, Clone)]
pub struct PanWedges<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
    track: Tone,
    fill: Tone,
}

/// Builds a dual-triangle center-out stereo panner bound to `v` (`0.5` = center).
pub fn pan_wedges<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> PanWedges<'t> {
    let norm = drive(ui, v, Axis::Horizontal, true);
    let id = v.hit_id();
    PanWedges {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
        track: Tone::Raised,
        fill: Tone::Accent,
    }
}

impl PanWedges<'_> {
    #[must_use]
    pub fn track(mut self, tone: Tone) -> Self {
        self.track = tone;
        self
    }
    #[must_use]
    pub fn fill_tone(mut self, tone: Tone) -> Self {
        self.fill = tone;
        self
    }
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for PanWedges<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let val = (norm * 2.0 - 1.0).clamp(-1.0, 1.0);
        let track_c = t.tone(Tone::Well).mix(t.tone(self.track), 0.52);
        let fill_c = t.tone(self.fill).mix(t.tone(Tone::Ink), self.hover * 0.16);
        let ink_c = t.tone(Tone::Ink);
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let fw = t.chrome.focus_width;
        let ckey = CanvasKey::new(0x7061_6e77)
            .f32(val)
            .f32(self.hover)
            .color(track_c)
            .color(fill_c)
            .color(ink_c)
            .opt_color(focus_c)
            .f32(fw)
            .finish();
        let h_default = (t.size.control * 0.65).max(12.0);
        let build = |id: Id, said: Option<(Cow<'static, str>, String)>| {
            let el = canvas_keyed(ckey, move |b| {
                let (x, y, w, h) = (b.x, b.y, b.w, b.h);
                let bot = y + h;
                let mid = x + w * 0.5;
                let gap = 1.0_f32;
                let l_end = (mid - gap * 0.5).max(x);
                let r_start = (mid + gap * 0.5).min(x + w);
                let l_span = (l_end - x).max(1e-3);
                let r_span = ((x + w) - r_start).max(1e-3);
                let left_y = |px: f32| y + h * (1.0 - ((l_end - px) / l_span).clamp(0.0, 1.0));
                let right_y = |px: f32| y + h * (1.0 - ((px - r_start) / r_span).clamp(0.0, 1.0));
                let trap = |x0: f32, x1: f32, y0: f32, y1: f32| {
                    poly(&[
                        Point::new(x0, bot),
                        Point::new(x1, bot),
                        Point::new(x1, y1),
                        Point::new(x0, y0),
                    ])
                };
                let mut out = vec![
                    Draw::fill(trap(x, l_end, left_y(x), left_y(l_end)), solid(track_c)),
                    Draw::fill(
                        trap(r_start, x + w, right_y(r_start), right_y(x + w)),
                        solid(track_c),
                    ),
                ];
                if val < -0.005 {
                    let px = (x + l_span * (1.0 + val)).clamp(x, l_end);
                    let py = left_y(px);
                    out.push(Draw::fill(
                        trap(px, l_end, py, left_y(l_end)),
                        solid(fill_c),
                    ));
                    out.push(Draw::fill(
                        fill_rect(px - 0.75, py, 1.5, (bot - py).max(1.0)),
                        solid(ink_c),
                    ));
                } else if val > 0.005 {
                    let px = (r_start + r_span * val).clamp(r_start, x + w);
                    let py = right_y(px);
                    out.push(Draw::fill(
                        trap(r_start, px, right_y(r_start), py),
                        solid(fill_c),
                    ));
                    out.push(Draw::fill(
                        fill_rect(px - 0.75, py, 1.5, (bot - py).max(1.0)),
                        solid(ink_c),
                    ));
                } else {
                    out.push(Draw::fill(
                        fill_rect(mid - 0.75, y + h * 0.22, 1.5, h * 0.78),
                        solid(ink_c),
                    ));
                }
                if let Some(fc) = focus_c {
                    let half = fw * 0.5;
                    out.push(Draw::stroke(
                        fill_rect(x + half, y + half, (w - fw).max(0.0), (h - fw).max(0.0)),
                        solid(fc),
                        stroke(fw, false),
                    ));
                }
                out
            })
            .w(Len::Fill)
            .h(h_default);
            said_as(el, said, "slider")
                .cursor(Cursor::EwResize)
                .focusable()
                .id(id)
        };
        if self.said.is_some() {
            return build(self.id, self.said);
        }
        let slot = CanvasKey::new(0x4d50_616e).of(&self.id).finish();
        let mkey = CanvasKey::new(0x4d50_616e)
            .u64(slot)
            .u64(ckey)
            .f32(h_default)
            .finish();
        let id = self.id;
        self.memo.memo(slot, mkey, move || build(id, None))
    }
}

// ------------------------------------------------------------ fader_meter --

/// Integrated vertical channel fader riding directly over a recessed dual L/R stereo dB gradient
/// meter (mixer channel strip): dark-red clip zone → amber 0 dB → lime → studio green, masked
/// above each channel's live peak with a translucent veil, dB scale ticks, and crisp white cap.
#[derive(Debug, Clone)]
pub struct FaderMeter<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
    peaks: [f32; 2],
    peak_hold: [f32; 2],
    clip: [bool; 2],
    mono: bool,
    cap_flush: bool,
    show_border: bool,
    zero_at: f32,
    ticks: Vec<f32>,
}

/// Builds a vertical fader integrated with a calibrated stereo L/R dB gradient meter.
/// `peaks` are normalised `0..=1` in the same vertical coordinate space as `v.norm()`.
pub fn fader_meter<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &mut impl Value,
    peaks: [f32; 2],
) -> FaderMeter<'t> {
    let norm = drive(ui, v, Axis::Vertical, false);
    let id = v.hit_id();
    FaderMeter {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
        peaks: [peaks[0].clamp(0.0, 1.0), peaks[1].clamp(0.0, 1.0)],
        peak_hold: [0.0, 0.0],
        clip: [false, false],
        mono: false,
        cap_flush: false,
        show_border: true,
        // Default -60..+12 dB mapping: 0 dB sits at 60/72 ≈ 0.833, ticks at -48, -24, -12 dB.
        zero_at: 60.0 / 72.0,
        ticks: vec![12.0 / 72.0, 36.0 / 72.0, 48.0 / 72.0],
    }
}

impl FaderMeter<'_> {
    /// Renders a single full-width bar for mono channels (reads `peaks[0]`).
    #[must_use]
    pub fn mono(mut self, mono: bool) -> Self {
        self.mono = mono;
        self
    }
    /// Keeps the fader cap and its dark backing strictly inside the meter bars/well width.
    #[must_use]
    pub fn cap_flush(mut self, flush: bool) -> Self {
        self.cap_flush = flush;
        self
    }
    /// Controls whether the outer hairline border around the well is drawn.
    #[must_use]
    pub fn border(mut self, show: bool) -> Self {
        self.show_border = show;
        self
    }
    /// Optional peak-hold marker positions (`0..=1` per channel).
    #[must_use]
    pub fn peak_hold(mut self, hold: [f32; 2]) -> Self {
        self.peak_hold = [hold[0].clamp(0.0, 1.0), hold[1].clamp(0.0, 1.0)];
        self
    }
    /// Optional clip indicator flags per channel.
    #[must_use]
    pub fn clip(mut self, clip: [bool; 2]) -> Self {
        self.clip = clip;
        self
    }
    /// Sets the normalised position (`0..=1`, bottom to top) of the `0 dB` unity line & clip knee.
    #[must_use]
    pub fn zero_at(mut self, norm: f32) -> Self {
        self.zero_at = norm.clamp(0.05, 0.98);
        self
    }
    /// Replaces the horizontal dB reference ticks (normalised `0..=1`, bottom to top).
    #[must_use]
    pub fn ticks(mut self, ticks: &[f32]) -> Self {
        self.ticks = ticks.iter().map(|&v| v.clamp(0.0, 1.0)).collect();
        self
    }
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for FaderMeter<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let peaks = self.peaks;
        let peak_hold = self.peak_hold;
        let clip = self.clip;
        let mono = self.mono;
        let cap_flush = self.cap_flush;
        let show_border = self.show_border;
        let zero_at = self.zero_at;
        let ticks = self.ticks;
        let well_c = t.tone(Tone::Well);
        let ink_c = t.tone(Tone::Ink);
        let border_c = t.tone(Tone::Hairline);
        let cap_c = ink_c.mix(Color::from_hex(0xFFFFFF), self.hover * 0.25);
        let hair = t.stroke.hairline;
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let fw = t.chrome.focus_width;
        let mut ck = CanvasKey::new(0x6661_6d74)
            .f32(norm)
            .f32(self.hover)
            .f32(peaks[0])
            .f32(peaks[1])
            .f32(peak_hold[0])
            .f32(peak_hold[1])
            .bool(clip[0])
            .bool(clip[1])
            .bool(mono)
            .bool(cap_flush)
            .bool(show_border)
            .f32(zero_at)
            .color(well_c)
            .color(ink_c)
            .color(border_c)
            .color(cap_c)
            .opt_color(focus_c)
            .f32(fw)
            .f32(hair)
            .u64(ticks.len() as u64);
        for &tk in &ticks {
            ck = ck.f32(tk);
        }
        let ckey = ck.finish();
        let w_default = (t.size.control * 1.25).max(24.0);
        let build = move |id: Id, said: Option<(Cow<'static, str>, String)>| {
            let el = canvas_keyed(ckey, move |b| {
                let (x, y, w, h) = (b.x, b.y, b.w, b.h);
                let pad = if cap_flush && !show_border {
                    1.0_f32
                } else {
                    2.0_f32
                };
                let gap = 1.5_f32;
                let inner_h = (h - pad * 2.0).max(1.0);
                let y_at = |u: f32| y + pad + inner_h * (1.0 - u.clamp(0.0, 1.0));
                let full_inner_w = (w - pad * 2.0).max(2.0);
                let (bar_w, rx0) = if mono {
                    (full_inner_w, x + pad)
                } else {
                    let bw = ((full_inner_w - gap) * 0.5).max(1.0);
                    (bw, x + pad + bw + gap)
                };
                let lx0 = x + pad;

                // Fixed top-to-bottom calibrated dB gradient anchored to full meter height:
                // +dB clip red -> 0 dB amber -> -12 dB lime -> -24..-60 dB studio green.
                let clip_stop = (1.0 - zero_at).clamp(0.05, 0.45);
                let grad = linear_stops(
                    Point::new(x, y + pad),
                    Point::new(x, y + h - pad),
                    &[
                        (0.0, Color::oklch(0.60, 0.22, 24.0)),
                        ((clip_stop - 0.02).max(0.02), Color::oklch(0.64, 0.21, 28.0)),
                        (clip_stop, Color::oklch(0.78, 0.17, 78.0)),
                        (
                            (clip_stop + 0.14).min(0.65),
                            Color::oklch(0.76, 0.16, 120.0),
                        ),
                        (0.62, Color::oklch(0.68, 0.16, 146.0)),
                        (1.0, Color::oklch(0.54, 0.13, 154.0)),
                    ],
                );

                let mut out = vec![Draw::fill(fill_rect(x, y, w, h), solid(well_c))];

                // Full-height gradient bar(s) veiled above each channel's live peak so the
                // calibrated dB zones remain legible even when silent.
                let veil = well_c.with_alpha(0.78);
                let channels: &[(f32, f32, f32, bool)] = if mono {
                    &[(lx0, peaks[0], peak_hold[0], clip[0])]
                } else {
                    &[
                        (lx0, peaks[0], peak_hold[0], clip[0]),
                        (rx0, peaks[1], peak_hold[1], clip[1]),
                    ]
                };
                for &(bx, pk, hold, clipped) in channels {
                    out.push(Draw::fill(
                        fill_rect(bx, y + pad, bar_w, inner_h),
                        grad.clone(),
                    ));
                    let py = y_at(pk);
                    let veil_h = (py - (y + pad)).max(0.0);
                    if veil_h > 0.25 {
                        out.push(Draw::fill(
                            fill_rect(bx, y + pad, bar_w, veil_h),
                            solid(veil),
                        ));
                    }
                    if hold > 0.01 {
                        let hy = y_at(hold);
                        out.push(Draw::fill(
                            fill_rect(bx, (hy - 0.5).max(y + pad), bar_w, 1.0),
                            solid(ink_c.with_alpha(0.82)),
                        ));
                    }
                    if clipped {
                        out.push(Draw::fill(
                            fill_rect(bx, y + pad, bar_w, 2.0_f32.min(inner_h)),
                            solid(Color::oklch(0.66, 0.22, 24.0)),
                        ));
                    }
                }

                // Subtle fader-level sheen below handle so fader level reads on silent channels.
                let fy = y_at(norm);
                let sheen_h = ((y + h - pad) - fy).max(0.0);
                if sheen_h > 0.5 {
                    out.push(Draw::fill(
                        fill_rect(x + pad, fy, full_inner_w, sheen_h),
                        solid(ink_c.with_alpha(0.06)),
                    ));
                }

                // dB scale ticks (-48, -24, -12) and brighter 0 dB unity line.
                for &tk in &ticks {
                    let ty = y_at(tk);
                    out.push(Draw::fill(
                        fill_rect(x + pad, ty - 0.5, full_inner_w, 1.0),
                        solid(ink_c.with_alpha(0.16)),
                    ));
                }
                let zy = y_at(zero_at);
                out.push(Draw::fill(
                    fill_rect(x + pad, zy - 0.5, full_inner_w, 1.0),
                    solid(ink_c.with_alpha(0.36)),
                ));

                // Outer well hairline border.
                if show_border {
                    out.push(Draw::stroke(
                        fill_rect(x + 0.5, y + 0.5, (w - 1.0).max(1.0), (h - 1.0).max(1.0)),
                        solid(border_c),
                        stroke(hair, false),
                    ));
                }

                // Crisp white horizontal fader cap riding over the meter.
                let cap_half = if cap_flush { 1.5_f32 } else { 2.5_f32 };
                let cy = fy.clamp(y + pad + cap_half + 1.0, y + h - pad - cap_half - 1.0);
                let (halo_x, halo_w, cap_x, cap_w) = if cap_flush {
                    (x + pad, full_inner_w, x + pad, full_inner_w)
                } else {
                    (x + 0.5, (w - 1.0).max(1.0), x + 1.0, (w - 2.0).max(1.0))
                };
                out.push(Draw::fill(
                    fill_rect(halo_x, cy - cap_half - 1.0, halo_w, cap_half * 2.0 + 2.0),
                    solid(well_c.with_alpha(0.85)),
                ));
                out.push(Draw::fill(
                    fill_rect(cap_x, cy - cap_half, cap_w, cap_half * 2.0),
                    solid(cap_c),
                ));
                if !cap_flush {
                    out.push(Draw::fill(
                        fill_rect(x + 2.0, cy - 0.5, (w - 4.0).max(1.0), 1.0),
                        solid(well_c.with_alpha(0.28)),
                    ));
                }
                if let Some(fc) = focus_c {
                    let half = fw * 0.5;
                    out.push(Draw::stroke(
                        fill_rect(x + half, y + half, (w - fw).max(0.0), (h - fw).max(0.0)),
                        solid(fc),
                        stroke(fw, false),
                    ));
                }
                out
            })
            .w(w_default)
            .h(Len::Fill);
            said_as(el, said, "slider")
                .cursor(Cursor::NsResize)
                .focusable()
                .id(id)
        };
        if self.said.is_some() {
            return build(self.id, self.said);
        }
        let slot = CanvasKey::new(0x4d46_6d74).of(&self.id).finish();
        let mkey = CanvasKey::new(0x4d46_6d74)
            .u64(slot)
            .u64(ckey)
            .f32(w_default)
            .finish();
        let id = self.id;
        self.memo.memo(slot, mkey, move || build(id, None))
    }
}

// ---------------------------------------------------------------- pan_bar --

/// Compact flat square horizontal bipolar pan bar (`0.5` = centre).
#[derive(Debug, Clone)]
pub struct PanBar<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
}

/// Builds a compact square horizontal pan bar bound to `v` (`0.5` = centre).
pub fn pan_bar<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> PanBar<'t> {
    let norm = drive(ui, v, Axis::Horizontal, true);
    let id = v.hit_id();
    PanBar {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
    }
}

impl PanBar<'_> {
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for PanBar<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let well_c = t.tone(Tone::Well);
        let fill_c = t.tone(Tone::Ink).with_alpha(0.22 + self.hover * 0.14);
        let tick_c = t.tone(Tone::Ink).with_alpha(0.88 + self.hover * 0.12);
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let fw = t.chrome.focus_width;
        let ckey = CanvasKey::new(0x7061_6e62)
            .f32(norm)
            .f32(self.hover)
            .color(well_c)
            .color(fill_c)
            .color(tick_c)
            .opt_color(focus_c)
            .f32(fw)
            .finish();
        let h_default = (t.size.control * 0.34).max(6.0);
        let build = move |id: Id, said: Option<(Cow<'static, str>, String)>| {
            let el = canvas_keyed(ckey, move |b| {
                let (x, y, w, h) = (b.x, b.y, b.w, b.h);
                let mid = x + w * 0.5;
                let px = x + w * norm;
                let mut out = vec![Draw::fill(fill_rect(x, y, w, h), solid(well_c))];
                if (norm - 0.5).abs() > 0.005 {
                    let x0 = mid.min(px);
                    let sw = (px - mid).abs();
                    out.push(Draw::fill(
                        fill_rect(x0, y + 1.0, sw, (h - 2.0).max(1.0)),
                        solid(fill_c),
                    ));
                }
                let tx = (px - 0.75).clamp(x, (x + w - 1.5).max(x));
                out.push(Draw::fill(fill_rect(tx, y, 1.5, h), solid(tick_c)));
                if let Some(fc) = focus_c {
                    let half = fw * 0.5;
                    out.push(Draw::stroke(
                        fill_rect(x + half, y + half, (w - fw).max(0.0), (h - fw).max(0.0)),
                        solid(fc),
                        stroke(fw, false),
                    ));
                }
                out
            })
            .w(Len::Fill)
            .h(h_default);
            said_as(el, said, "slider")
                .cursor(Cursor::EwResize)
                .focusable()
                .id(id)
        };
        if self.said.is_some() {
            return build(self.id, self.said);
        }
        let slot = CanvasKey::new(0x4d50_6162).of(&self.id).finish();
        let mkey = CanvasKey::new(0x4d50_6162)
            .u64(slot)
            .u64(ckey)
            .f32(h_default)
            .finish();
        let id = self.id;
        self.memo.memo(slot, mkey, move || build(id, None))
    }
}

// --------------------------------------------------------------- send_bar --

/// Compact flat square horizontal fill bar for inline strip send levels.
#[derive(Debug, Clone)]
pub struct SendBar<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    id: Id,
    said: Option<(Cow<'static, str>, String)>,
    norm: f64,
    hover: f32,
    focus: bool,
}

/// Builds a compact square horizontal fill bar bound to `v` (`0..=1`).
pub fn send_bar<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> SendBar<'t> {
    let norm = drive(ui, v, Axis::Horizontal, true);
    let id = v.hit_id();
    SendBar {
        t,
        memo: ui.memo_token(),
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        said: said(ui, v),
        id,
        norm,
    }
}

impl SendBar<'_> {
    #[must_use]
    pub fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for SendBar<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let well_c = t.tone(Tone::Well);
        let fill_c = t.tone(Tone::Ink).with_alpha(0.14 + self.hover * 0.12);
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let fw = t.chrome.focus_width;
        let ckey = CanvasKey::new(0x7365_6e64)
            .f32(norm)
            .f32(self.hover)
            .color(well_c)
            .color(fill_c)
            .opt_color(focus_c)
            .f32(fw)
            .finish();
        let h_default = (t.size.control * 0.55).max(11.0);
        let build = move |id: Id, said: Option<(Cow<'static, str>, String)>| {
            let el = canvas_keyed(ckey, move |b| {
                let (x, y, w, h) = (b.x, b.y, b.w, b.h);
                let mut out = vec![Draw::fill(fill_rect(x, y, w, h), solid(well_c))];
                let fw_px = (w * norm).max(0.0);
                if fw_px > 0.5 {
                    out.push(Draw::fill(fill_rect(x, y, fw_px, h), solid(fill_c)));
                }
                if let Some(fc) = focus_c {
                    let half = fw * 0.5;
                    out.push(Draw::stroke(
                        fill_rect(x + half, y + half, (w - fw).max(0.0), (h - fw).max(0.0)),
                        solid(fc),
                        stroke(fw, false),
                    ));
                }
                out
            })
            .w(Len::Fill)
            .h(h_default);
            said_as(el, said, "slider")
                .cursor(Cursor::EwResize)
                .focusable()
                .id(id)
        };
        if self.said.is_some() {
            return build(self.id, self.said);
        }
        let slot = CanvasKey::new(0x4d53_656e).of(&self.id).finish();
        let mkey = CanvasKey::new(0x4d53_656e)
            .u64(slot)
            .u64(ckey)
            .f32(h_default)
            .finish();
        let id = self.id;
        self.memo.memo(slot, mkey, move || build(id, None))
    }
}
