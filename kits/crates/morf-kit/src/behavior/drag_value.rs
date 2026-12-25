//! One number, dragged, wheeled or stepped: knobs, sliders, faders and number fields.

use std::f32::consts::{PI, TAU};

use morf::prelude::{Button, Key, Mods, Vec2};

use super::event::distance;
use super::{Behavior, Edit, Event, Flow, Geometry, Tx};
use crate::value_core::{FINE_DRAG_SCALE, Grip, snap};

/// Which pointer motion raises the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Travel {
    /// Up.
    #[default]
    Vertical,
    /// Right.
    Horizontal,
    /// Up and right together, so a knob turns either way.
    Diagonal,
    /// Clockwise around the centre.
    Circular,
}

/// Px of travel over the whole range when the control has no size to measure.
const FALLBACK_THROW: f32 = 160.0;
/// Radians over the whole range of a [`Travel::Circular`] drag: the usual 270° knob arc.
const CIRCULAR_SWEEP: f32 = 1.5 * PI;
/// Px around the centre where the pointer has no usable angle.
const HUB: f32 = 2.0;
/// Px of diagonal travel that turns a knob over its whole range.
const KNOB_THROW: f32 = 160.0;
/// Part of the range one key or wheel step moves a continuous value.
const STEP: f64 = 0.05;
/// How finely a step over a grid looks for the next point.
const SEEK: u32 = 4096;

/// What a press with Alt held does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AltClick {
    /// Resets the value.
    #[default]
    Reset,
    /// Leaves the value alone: the control opens its text field, see [`super::Cx::asks_to_type`].
    Type,
    /// Drags as any press does: the snap reads Alt itself.
    Drag,
}

/// Where a hand at a normalized value, with these modifiers held, puts it; `None` for just there.
type Snap<'a> = &'a (dyn Fn(f64, Mods) -> Option<f64> + 'a);

/// Drags a normalized `0..=1` value.
///
/// Shift moves [`morf::prelude::FINE_DRAG`] as far, and never jumps when it is pressed or let go
/// mid-drag. A double click or Alt-click resets. Arrows, Home, End and the wheel step.
#[derive(Clone, Copy)]
pub struct DragValue<'a> {
    travel: Travel,
    throw: Option<f32>,
    default: f64,
    steps: usize,
    step: f64,
    snap: Option<Snap<'a>>,
    jump: bool,
    wheel: bool,
    alt: AltClick,
    enabled: bool,
}

impl std::fmt::Debug for DragValue<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragValue")
            .field("travel", &self.travel)
            .field("throw", &self.throw)
            .field("steps", &self.steps)
            .finish_non_exhaustive()
    }
}

impl<'a> DragValue<'a> {
    #[must_use]
    pub const fn new(travel: Travel) -> Self {
        Self {
            travel,
            throw: None,
            default: 0.0,
            steps: 0,
            step: STEP,
            snap: None,
            jump: false,
            wheel: true,
            alt: AltClick::Reset,
            enabled: true,
        }
    }
    #[must_use]
    pub const fn vertical() -> Self {
        Self::new(Travel::Vertical)
    }
    #[must_use]
    pub const fn horizontal() -> Self {
        Self::new(Travel::Horizontal)
    }
    #[must_use]
    pub const fn circular() -> Self {
        Self::new(Travel::Circular)
    }
    /// A rotary control: up or right raises it.
    #[must_use]
    pub const fn knob() -> Self {
        Self::new(Travel::Diagonal).throw(KNOB_THROW)
    }
    /// Fixes the travel over the whole range to `px`, in place of the control's own extent.
    #[must_use]
    pub const fn throw(mut self, px: f32) -> Self {
        self.throw = Some(px);
        self
    }
    /// What a double click or Alt-click resets to.
    #[must_use]
    pub const fn default(mut self, norm: f64) -> Self {
        self.default = norm;
        self
    }
    /// Discrete positions past the first; 0 is continuous.
    #[must_use]
    pub const fn steps(mut self, steps: usize) -> Self {
        self.steps = steps;
        self
    }
    /// Part of the range one arrow key or wheel notch moves a continuous value.
    #[must_use]
    pub const fn step(mut self, part: f64) -> Self {
        self.step = part;
        self
    }
    /// Lands the hand on detents or a grid. The drag itself stays unrounded, so a slow one still
    /// leaves a snap point; an arrow key goes to the next one.
    #[must_use]
    pub const fn snap(mut self, snap: Snap<'a>) -> Self {
        self.snap = Some(snap);
        self
    }
    #[must_use]
    pub const fn alt_click(mut self, alt: AltClick) -> Self {
        self.alt = alt;
        self
    }
    /// Off, it takes no input, and a drag that was open is undone.
    #[must_use]
    pub const fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    /// A press first moves the value to the pointer, as on a slider track.
    #[must_use]
    pub const fn jump(mut self) -> Self {
        self.jump = true;
        self
    }
    /// Leaves the wheel to the list this control sits in.
    #[must_use]
    pub const fn no_wheel(mut self) -> Self {
        self.wheel = false;
        self
    }

    fn extent(&self, g: &Geometry) -> f32 {
        if self.travel == Travel::Circular {
            return CIRCULAR_SWEEP;
        }
        self.throw
            .or_else(|| {
                g.area().map(|r| match self.travel {
                    Travel::Horizontal => r.w,
                    Travel::Diagonal => r.w + r.h,
                    Travel::Vertical | Travel::Circular => r.h,
                })
            })
            .unwrap_or(FALLBACK_THROW)
    }

    /// Where on the track `pos` is, when a press should go there.
    fn track(&self, pos: Vec2, g: &Geometry) -> Option<f64> {
        let r = g.area().filter(|_| self.jump)?;
        match self.travel {
            Travel::Vertical => Some(f64::from(1.0 - (pos.y - r.y) / r.h)),
            Travel::Horizontal => Some(f64::from((pos.x - r.x) / r.w)),
            Travel::Diagonal | Travel::Circular => None,
        }
    }

    /// The motion from `a` to `b` in units of [`Self::extent`]; `None` while it has no meaning yet.
    fn delta(&self, a: Vec2, b: Vec2, g: &Geometry) -> Option<f32> {
        match self.travel {
            Travel::Vertical => Some(a.y - b.y),
            Travel::Horizontal => Some(b.x - a.x),
            Travel::Diagonal => Some((b.x - a.x) + (a.y - b.y)),
            Travel::Circular => {
                let r = g.area()?;
                let c = Vec2::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
                if distance(a, c) < HUB || distance(b, c) < HUB {
                    return None;
                }
                let turn = (b.y - c.y).atan2(b.x - c.x) - (a.y - c.y).atan2(a.x - c.x);
                Some((turn + PI).rem_euclid(TAU) - PI)
            }
        }
    }

    fn snapped(&self, norm: f64, mods: Mods) -> Option<f64> {
        self.snap.and_then(|f| f(norm, mods))
    }

    fn land(&self, norm: f64, mods: Mods) -> f64 {
        let norm = snap(norm, 0);
        snap(self.snapped(norm, mods).unwrap_or(norm), self.steps)
    }

    /// `value` moved by `count` key or wheel steps.
    fn stepped(&self, value: f64, count: f64, mods: Mods) -> f64 {
        let size = match self.steps {
            0 if mods.shift => self.step * f64::from(FINE_DRAG_SCALE),
            0 => self.step,
            n => 1.0 / n as f64,
        };
        let from = snap(value, 0);
        if self.steps != 0 || self.snapped(from, mods).is_none() {
            return self.land(from + count * size, mods);
        }
        // Past the next point of a grid; past a detent in as many steps as that takes.
        let dir = count.signum();
        let (first, stride) = if self.gridded(from, mods) {
            (0.0, dir / f64::from(SEEK))
        } else {
            (count * size, dir * size)
        };
        (0..=SEEK)
            .map(|i| self.land(from + first + f64::from(i) * stride, mods))
            .find(|at| (at - from) * dir > 1e-6)
            .unwrap_or(from)
    }

    /// Whether Ctrl or Command picks a snap grid here.
    fn gridded(&self, at: f64, m: Mods) -> bool {
        m.command() && self.snapped(at, m).is_some()
    }

    /// Alt keys belong to the host, and Ctrl keys too when no grid reads them.
    fn is_shortcut(&self, at: f64, m: Mods) -> bool {
        m.alt || m.command() && !self.gridded(at, m)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DragValueState {
    tx: Tx<f64>,
    grip: Grip,
    last: Vec2,
    /// Wheel travel not yet worth a whole step of a stepped value.
    notches: f64,
}

impl DragValueState {
    /// The hand's value while dragging: draw this over a model that rounds or lags.
    #[must_use]
    pub fn live(&self) -> Option<f64> {
        self.tx.live().copied()
    }
}

impl Behavior for DragValue<'_> {
    type Value = f64;
    type State = DragValueState;
    type Out = Edit<f64>;

    fn event(
        &self,
        s: &mut DragValueState,
        value: &mut f64,
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<Edit<f64>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let open = s.tx.is_open();
        let mut out = Vec::new();
        match *event {
            _ if open && (event.cancels() || !self.enabled) => s.tx.cancel(value, &mut out),
            _ if !self.enabled => return Flow::default(),
            Event::Press {
                pos,
                button: Button::Primary,
                clicks,
                mods,
            } => {
                if clicks == 2 || mods.alt && self.alt == AltClick::Reset {
                    s.tx.step(value, snap(self.default, 0), &mut out);
                    return Flow::used(out);
                }
                if mods.alt && self.alt == AltClick::Type {
                    return Flow::used(out);
                }
                s.tx.begin(*value, &mut out);
                s.last = pos;
                let track = self.track(pos, g);
                s.grip = Grip::new(track.unwrap_or(*value));
                if let Some(at) = track {
                    s.tx.preview(value, self.land(at, mods), &mut out);
                }
            }
            Event::Move { pos, mods } if open => {
                let Some(delta) = self.delta(s.last, pos, g) else {
                    // Take the angle up again once the pointer is clear of the hub.
                    s.last = pos;
                    return Flow::used(out);
                };
                s.last = pos;
                // A jumped track follows the pointer; a relative drag turns back at once.
                let clamp = self.track(pos, g).is_none();
                if let Some(at) = s.grip.drag(delta, self.extent(g), mods.shift, clamp) {
                    s.tx.preview(value, self.land(at, mods), &mut out);
                }
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if open => s.tx.commit(&mut out),
            Event::Wheel { delta, mods, .. } if self.wheel && !open => {
                // Shift turns some hosts' vertical wheel sideways, so the larger axis counts.
                let px = if delta.x.abs() > delta.y.abs() {
                    delta.x
                } else {
                    -delta.y
                };
                let notches = f64::from(px / Event::WHEEL_NOTCH);
                let count = if self.steps == 0 && !self.gridded(*value, mods) {
                    notches
                } else {
                    s.notches += notches;
                    let whole = s.notches.trunc();
                    s.notches -= whole;
                    whole
                };
                let next = self.stepped(*value, count, mods);
                if count != 0.0 && next != *value {
                    s.tx.step(value, next, &mut out);
                }
            }
            Event::Key { press, .. } if !open && !self.is_shortcut(*value, press.mods) => {
                let next = match press.key {
                    Key::Up | Key::Right => self.stepped(*value, 1.0, press.mods),
                    Key::Down | Key::Left => self.stepped(*value, -1.0, press.mods),
                    Key::Home => 0.0,
                    Key::End => 1.0,
                    _ => return Flow::default(),
                };
                if next != *value {
                    s.tx.step(value, next, &mut out);
                }
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &DragValueState) -> bool {
        s.tx.is_open()
    }
}
