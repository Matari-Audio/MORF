//! Zooming and panning a window over data: timelines, plots, maps.

use morf::prelude::{Button, Vec2};

use super::event::hold;
use super::{Behavior, Edit, Event, Flow, Geometry, Tx};

/// A range of data units, `lo` first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub lo: f64,
    pub hi: f64,
}

impl Default for Span {
    fn default() -> Self {
        Self::UNIT
    }
}

impl Span {
    pub const UNIT: Self = Self::new(0.0, 1.0);

    #[must_use]
    pub const fn new(lo: f64, hi: f64) -> Self {
        Self { lo, hi }
    }
    #[must_use]
    pub const fn len(self) -> f64 {
        self.hi - self.lo
    }
    /// Whether it holds no usable range: reversed, zero or not a number.
    #[must_use]
    pub fn is_empty(self) -> bool {
        !(self.len() > 0.0 && self.len().is_finite())
    }
    /// The data value at `frac` of the way along.
    #[must_use]
    pub fn at(self, frac: f64) -> f64 {
        self.lo + self.len() * frac
    }
    /// How far along `v` is; 0 in an empty span.
    #[must_use]
    pub fn frac(self, v: f64) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            (v - self.lo) / self.len()
        }
    }
}

/// The data window a plot shows: `x` left to right, `y` bottom to top.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct View {
    pub x: Span,
    pub y: Span,
}

impl View {
    #[must_use]
    pub const fn new(x: Span, y: Span) -> Self {
        Self { x, y }
    }

    /// The data point under `pos`, or `None` when the plot has no area.
    #[must_use]
    pub fn data_at(&self, pos: Vec2, g: &Geometry) -> Option<(f64, f64)> {
        let (fx, fy) = fracs(pos, g)?;
        Some((self.x.at(fx), self.y.at(fy)))
    }
}

fn fracs(pos: Vec2, g: &Geometry) -> Option<(f64, f64)> {
    let r = g.area()?;
    Some((
        f64::from(pos.x - r.x) / f64::from(r.w),
        1.0 - f64::from(pos.y - r.y) / f64::from(r.h),
    ))
}

/// Which axes the view moves on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PanAxes {
    #[default]
    Both,
    X,
    Y,
}

/// Wheel px that zoom by a factor of e.
const ZOOM_PX: f64 = 240.0;

/// Moves a [`View`] inside `limits`. Plain wheel pans in 2D (Shift+vertical wheel pans
/// horizontally); Ctrl/Cmd+wheel zooms and keeps the data under the pointer there; a middle or Alt
/// drag pans; a double click fits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanZoom {
    limits: View,
    fit: View,
    min_span: f64,
    axes: PanAxes,
}

impl PanZoom {
    /// The view never leaves `limits`, and a double click shows all of it.
    #[must_use]
    pub const fn new(limits: View) -> Self {
        Self {
            limits,
            fit: limits,
            min_span: 1e-6,
            axes: PanAxes::Both,
        }
    }
    /// One horizontal axis, as in a timeline.
    #[must_use]
    pub const fn timeline(limits: Span) -> Self {
        Self::new(View::new(limits, Span::UNIT)).axes(PanAxes::X)
    }
    #[must_use]
    pub const fn axes(mut self, axes: PanAxes) -> Self {
        self.axes = axes;
        self
    }
    /// What a double click shows instead of all of the limits.
    #[must_use]
    pub const fn fit(mut self, view: View) -> Self {
        self.fit = view;
        self
    }
    /// The smallest range either axis zooms in to, as a part of its limits.
    #[must_use]
    pub const fn min_span(mut self, part: f64) -> Self {
        self.min_span = part;
        self
    }

    /// `from` with each live axis moved by `f(span, limits, axis index)`, then held in the limits.
    fn moved(&self, from: View, f: impl Fn(Span, usize) -> Span) -> View {
        let axis = |on: bool, i: usize, from: Span, limits: Span| {
            if !on || limits.is_empty() {
                return from;
            }
            let base = if from.is_empty() { limits } else { from };
            let next = f(base, i);
            let len = hold(next.len(), limits.len() * self.min_part(), limits.len());
            let lo = hold(next.lo, limits.lo, limits.hi - len);
            if lo.is_finite() && len.is_finite() {
                Span::new(lo, lo + len)
            } else {
                from
            }
        };
        View::new(
            axis(self.axes != PanAxes::Y, 0, from.x, self.limits.x),
            axis(self.axes != PanAxes::X, 1, from.y, self.limits.y),
        )
    }

    fn min_part(&self) -> f64 {
        if self.min_span.is_nan() {
            1.0
        } else {
            // Below this, `f64` cannot tell the two ends of the window apart.
            self.min_span.clamp(1e-12, 1.0)
        }
    }

    /// `from` scaled by `scale` about the data under `pos`.
    fn zoomed(&self, from: View, scale: f64, pos: Vec2, g: &Geometry) -> View {
        let Some((fx, fy)) = fracs(pos, g) else {
            return from;
        };
        self.moved(from, |s, i| {
            let frac = if i == 0 { fx } else { fy };
            // Held before anchoring, so zooming against a stop does not slide the view.
            let limits = if i == 0 { self.limits.x } else { self.limits.y };
            let len = hold(
                s.len() * scale,
                limits.len() * self.min_part(),
                limits.len(),
            );
            let lo = s.at(frac) - len * frac;
            Span::new(lo, lo + len)
        })
    }

    /// `from` dragged by `d` px, the data following the hand.
    fn panned(&self, from: View, d: Vec2, g: &Geometry) -> View {
        let Some(r) = g.area() else {
            return from;
        };
        self.moved(from, |s, i| {
            let part = if i == 0 { -d.x / r.w } else { d.y / r.h };
            let by = s.len() * f64::from(part);
            Span::new(s.lo + by, s.hi + by)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PanZoomState {
    tx: Tx<View>,
    held: Option<(Button, Vec2)>,
}

impl PanZoomState {
    /// Whether a drag is panning: what shows the grabbing cursor.
    #[must_use]
    pub const fn is_panning(&self) -> bool {
        self.held.is_some()
    }
}

impl Behavior for PanZoom {
    type Value = View;
    type State = PanZoomState;
    type Out = Edit<View>;

    fn event(
        &self,
        s: &mut PanZoomState,
        value: &mut View,
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<Edit<View>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let mut out = Vec::new();
        match *event {
            _ if event.cancels() && s.held.is_some() => {
                s.held = None;
                s.tx.cancel(value, &mut out);
            }
            Event::Press {
                pos, button, mods, ..
            } if button == Button::Middle || (button == Button::Primary && mods.alt) => {
                s.tx.begin(*value, &mut out);
                s.held = Some((button, pos));
            }
            Event::Press {
                button: Button::Primary,
                clicks: 2,
                ..
            } => {
                let fit = self.moved(*value, |_, i| if i == 0 { self.fit.x } else { self.fit.y });
                // A pan the other button still holds ends here, kept.
                s.held = None;
                s.tx.commit(&mut out);
                if fit != *value {
                    s.tx.step(value, fit, &mut out);
                }
            }
            Event::Move { pos, .. } => {
                let (Some((_, from)), Some(before)) = (s.held, s.tx.before().copied()) else {
                    return Flow::default();
                };
                let d = Vec2::new(pos.x - from.x, pos.y - from.y);
                let next = if d == Vec2::ZERO {
                    before
                } else {
                    self.panned(before, d, g)
                };
                s.tx.preview(value, next, &mut out);
            }
            Event::Release { button, .. } if s.held.is_some_and(|(b, _)| b == button) => {
                s.held = None;
                s.tx.commit(&mut out);
            }
            Event::Wheel { pos, delta, mods } if s.held.is_none() => {
                let next = if mods.command() {
                    let scale = (f64::from(delta.y) / ZOOM_PX).exp();
                    self.zoomed(*value, scale, pos, g)
                } else {
                    let (dx, dy) = if mods.shift && delta.x.abs() <= 1e-4 {
                        (delta.y, 0.0)
                    } else {
                        (delta.x, delta.y)
                    };
                    let d = match self.axes {
                        PanAxes::Both => Vec2::new(-dx, -dy),
                        PanAxes::X => Vec2::new(if dx.abs() >= dy.abs() { -dx } else { -dy }, 0.0),
                        PanAxes::Y => Vec2::new(0.0, -dy),
                    };
                    self.panned(*value, d, g)
                };
                if next != *value {
                    s.tx.step(value, next, &mut out);
                }
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &PanZoomState) -> bool {
        s.held.is_some()
    }
}
