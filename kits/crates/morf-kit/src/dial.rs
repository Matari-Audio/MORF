//! Material 3 Expressive rotary dials: rotating harmonic scalloped cap (`cookie-9`),
//! tapered wavy 270° progress arc, radial indicator, and crisp tabular numeral readout.

use crate::behavior::{Cx, DragValue};
use crate::paint::{disc, on_sweep, scalloped, solid, stroke, sweep, wavy_sweep};
use crate::{Face, Tokens, Tone, Type, Value, label};
use morf::geometry::Point;
use morf::prelude::{A11y, El, IntoEl, Len, col, stack};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};

/// Visual recipe for [`dial`]. All lengths are shares of the dial radius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DialStyle {
    pub ring: f32,
    pub width: f32,
    pub hover_width: f32,
    pub gap: f32,
    pub scallop_lobes: u8,
    pub wavy_amp: f32,
    pub wavy_cycles: f32,
    pub pointer: bool,
    pub readout_text: bool,
    pub round: bool,
    pub track: Tone,
    pub arc: Tone,
    pub face: Tone,
    pub rim: Tone,
}

impl DialStyle {
    /// Material 3 Expressive rotary knob: tapered wavy progress arc framing a rotating
    /// harmonic scalloped cap (`cookie-9`) with crisp tabular numeral readout.
    #[must_use]
    pub const fn expressive() -> Self {
        Self {
            ring: 0.90,
            width: 0.088,
            hover_width: 0.112,
            gap: 0.095,
            scallop_lobes: 9,
            wavy_amp: 0.022,
            wavy_cycles: 14.0,
            pointer: true,
            readout_text: true,
            round: true,
            track: Tone::Hairline,
            arc: Tone::Accent,
            face: Tone::Raised,
            rim: Tone::Hairline,
        }
    }

    /// Hero stage dial framing the circular optical lens with a subtle M3 wavy outer arc.
    #[must_use]
    pub const fn stage() -> Self {
        Self {
            ring: 0.952,
            width: 0.042,
            hover_width: 0.054,
            gap: 0.036,
            scallop_lobes: 0,
            wavy_amp: 0.011,
            wavy_cycles: 24.0,
            pointer: false,
            readout_text: false,
            round: true,
            track: Tone::Hairline,
            arc: Tone::Accent,
            face: Tone::Well,
            rim: Tone::Hairline,
        }
    }
}

/// Interactive instrument dial bound to a [`Value`].
#[derive(Debug)]
pub struct Dial<'t> {
    t: &'t Tokens,
    id: morf::Id,
    name: String,
    value_text: String,
    norm: f64,
    hover: f32,
    focus: bool,
    style: DialStyle,
    fill: bool,
}

/// Builds a [`Dial`] bound to `v`.
pub fn dial<'t, V: Value + 't>(ui: &mut morf::Ui, t: &'t Tokens, v: &'t mut V) -> Dial<'t> {
    let id = v.hit_id();
    let norm = Cx::new(ui).drag(v, &DragValue::knob().no_wheel());
    Dial {
        t,
        id,
        name: v.label().into_owned(),
        value_text: v.text(),
        norm,
        hover: crate::hover(ui, t, id),
        focus: ui.focus_visible(id),
        style: DialStyle::expressive(),
        fill: false,
    }
}

impl Dial<'_> {
    #[must_use]
    pub const fn style(mut self, style: DialStyle) -> Self {
        self.style = style;
        self
    }
    #[must_use]
    pub const fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    #[must_use]
    pub const fn norm(&self) -> f64 {
        self.norm
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Dial<'_> {
    fn into_el(self) -> El {
        let (t, s) = (self.t, self.style);
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let arc_c = if self.hover > 0.0 {
            t.tone(s.arc).mix(t.tone(Tone::Ink), self.hover * 0.2)
        } else {
            t.tone(s.arc)
        };
        let (track_c, face_c) = (t.tone(s.track).with_alpha(0.30), t.tone(s.face));
        let sh_c = t
            .tone(Tone::Well)
            .mix(morf::Color::from_rgba8(0, 0, 0, 255), 0.75);
        let rim_c = t
            .tone(s.rim)
            .mix(arc_c, self.hover * 0.35)
            .with_alpha(if s.scallop_lobes > 0 { 0.32 } else { 0.55 });
        let focus_c = self.focus.then(|| t.tone(t.chrome.focus_ring));
        let (hair, fw, hover) = (t.stroke.hairline, t.chrome.focus_width, self.hover);
        let key = CanvasKey::new(0x6469_616c)
            .f32(norm)
            .f32(hover)
            .f32(s.ring)
            .f32(s.width)
            .f32(s.gap)
            .u64(u64::from(s.scallop_lobes))
            .f32(s.wavy_amp)
            .f32(s.wavy_cycles)
            .bool(s.pointer)
            .bool(s.round)
            .color(arc_c)
            .color(track_c)
            .color(face_c)
            .color(rim_c)
            .opt_color(focus_c)
            .finish();

        let el = canvas_keyed(key, move |r| {
            let rad = r.w.min(r.h) * 0.5;
            let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
            let w = rad * (s.width + (s.hover_width - s.width).max(0.0) * hover);
            let ring_r = rad * s.ring - (w - rad * s.width) * 0.5;
            let face_r = (rad * (s.ring - s.width * 0.5 - s.gap)).max(0.0);
            let rot = (135.0_f32 + norm * 270.0).to_radians();
            let mut out = Vec::with_capacity(10);
            if s.scallop_lobes > 0 {
                let sh_col = sh_c;
                for (dy, scale, a) in [
                    (0.095, 1.03, 0.14),
                    (0.055, 1.01, 0.22),
                    (0.025, 1.00, 0.28),
                ] {
                    let sh = scalloped(
                        Point::new(c.x, c.y + face_r * dy),
                        face_r * scale,
                        s.scallop_lobes,
                        0.048,
                        rot,
                    );
                    out.push(Draw::fill(sh, solid(sh_col.with_alpha(a))));
                }
            }
            let cap = if s.scallop_lobes > 0 {
                scalloped(c, face_r, s.scallop_lobes, 0.048, rot)
            } else {
                disc(c, face_r)
            };
            out.push(Draw::fill(cap.clone(), solid(face_c)));
            out.push(Draw::stroke(cap, solid(rim_c), stroke(hair, false)));
            out.push(Draw::stroke(
                sweep(c, ring_r, 0.0, 1.0),
                solid(track_c),
                stroke(w, s.round),
            ));
            if norm > 0.001 {
                let active_path = if s.wavy_amp > 0.0 && norm > 0.04 {
                    wavy_sweep(c, ring_r, norm, rad * s.wavy_amp, s.wavy_cycles)
                } else {
                    sweep(c, ring_r, 0.0, norm)
                };
                out.push(Draw::stroke(active_path, solid(arc_c), stroke(w, s.round)));
            }
            if s.pointer {
                let tip = if s.scallop_lobes > 0 { 0.80 } else { 0.87 };
                let (p0, p1) = (
                    on_sweep(c, face_r * 0.60, norm),
                    on_sweep(c, face_r * tip, norm),
                );
                out.push(Draw::stroke(
                    Path::polyline(&[p0, p1]),
                    solid(arc_c),
                    stroke((rad * 0.068).max(2.4), s.round),
                ));
            }
            if let Some(fc) = focus_c {
                out.push(Draw::stroke(
                    disc(c, (rad - fw * 0.5).max(0.0)),
                    solid(fc),
                    stroke(fw, false),
                ));
            }
            out
        });
        let el = if s.readout_text {
            let pct = (norm * 100.0).round() as u32;
            let num = col![
                label(t, format!("{pct}"))
                    .ty(Type::Body)
                    .face(Face::Head)
                    .el()
            ]
            .center()
            .full()
            .pass_through();
            stack![el.full().pass_through(), num]
        } else {
            el
        };
        let el = if self.fill {
            el.w(Len::Fill).h(Len::Fill)
        } else {
            el.size(t.size.knob, t.size.knob)
        };
        el.id(self.id)
            .control(A11y::new(self.name, "slider").value(self.value_text))
    }
}
