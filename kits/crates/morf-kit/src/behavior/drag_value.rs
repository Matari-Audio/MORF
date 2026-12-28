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
/// Px of vertical travel that turns a knob over its whole range.
const KNOB_THROW: f32 = 160.0;
/// Part of the range one key or wheel step moves a continuous value.
const STEP: f64 = 0.05;
/// Multiplier for default `PageUp`/`PageDown` coarse steps relative to `step`.
const PAGE_MULTIPLIER: f64 = 4.0;
/// How finely a step over a grid looks for the next point.
const SEEK: u32 = 4096;

/// Active modifier mode during an open [`DragValue`] gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DragMode {
    /// Standard 1:1 drag travel with resting detents active.
    #[default]
    Normal,
    /// Precision drag scaled by [`morf::prelude::FINE_DRAG`] (`Shift` held).
    Fine,
    /// Coarse snap grid active (`Ctrl`/`Cmd` held).
    CoarseSnap,
    /// Detents and snap grid bypassed (`Alt` held).
    FreeBypass,
}

impl DragMode {
    fn from_mods(mods: Mods) -> Self {
        if mods.alt {
            Self::FreeBypass
        } else if mods.command() {
            Self::CoarseSnap
        } else if mods.shift {
            Self::Fine
        } else {
            Self::Normal
        }
    }
}

/// Live snapshot of an open [`DragValue`] gesture for HUDs, rings, and readout overlays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragInfo {
    /// Current landed normalized value.
    pub live: f64,
    /// Normalized value where the gesture started (the transaction's restore point).
    pub anchor: f64,
    /// Active drag modifier mode.
    pub mode: DragMode,
    /// Whether the pointer is currently held on a resting detent.
    pub at_detent: bool,
}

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
    page_step: Option<f64>,
    snap: Option<Snap<'a>>,
    jump: bool,
    wheel: bool,
    alt: AltClick,
    enabled: bool,
    threshold: f32,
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
            page_step: None,
            snap: None,
            jump: false,
            wheel: true,
            alt: AltClick::Reset,
            enabled: true,
            threshold: 0.0,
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
    /// A rotary control: dragging up raises it, dragging down lowers it.
    #[must_use]
    pub const fn knob() -> Self {
        Self::new(Travel::Vertical).throw(KNOB_THROW)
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
    /// Part of the range one `PageUp`/`PageDown` key moves a continuous value.
    /// Defaults to four times [`Self::step`] (`0.2` by default).
    #[must_use]
    pub const fn page_step(mut self, part: f64) -> Self {
        self.page_step = Some(part);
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
    /// Whether pointer, wheel, and keyboard input are enabled on this drag configuration.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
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
    /// Defers `Edit::Begin` until pointer travel exceeds `px` (when not [`Self::jump`]), so a
    /// stationary click-to-type never emits a spurious empty `Begin`/`End` host gesture.
    #[must_use]
    pub const fn threshold(mut self, px: f32) -> Self {
        self.threshold = if px.is_finite() && px > 0.0 { px } else { 0.0 };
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

    fn land_with_detent(&self, norm: f64, mods: Mods) -> (f64, bool) {
        let norm = snap(norm, 0);
        let snapped = self.snapped(norm, mods);
        let mode = DragMode::from_mods(mods);
        let at_detent =
            !matches!(mode, DragMode::FreeBypass | DragMode::CoarseSnap) && snapped.is_some();
        (snap(snapped.unwrap_or(norm), self.steps), at_detent)
    }

    fn land(&self, norm: f64, mods: Mods) -> f64 {
        self.land_with_detent(norm, mods).0
    }

    /// `value` moved by `count` key or wheel steps, using `base_step` for continuous controls.
    fn stepped_with(&self, value: f64, count: f64, base_step: f64, mods: Mods) -> f64 {
        let size = match self.steps {
            0 if mods.shift => base_step * f64::from(FINE_DRAG_SCALE),
            0 => base_step,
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

    /// `value` moved by `count` key or wheel steps.
    fn stepped(&self, value: f64, count: f64, mods: Mods) -> f64 {
        self.stepped_with(value, count, self.step, mods)
    }

    /// `value` moved by one `PageUp` (`+1.0`) or `PageDown` (`-1.0`) coarse step.
    fn page_stepped(&self, value: f64, dir: f64, mods: Mods) -> f64 {
        if self.steps != 0 {
            let count = dir * PAGE_MULTIPLIER;
            return self.stepped_with(value, count, self.step, mods);
        }
        let page = self
            .page_step
            .filter(|p| p.is_finite() && *p > 0.0)
            .unwrap_or(self.step * PAGE_MULTIPLIER);
        self.stepped_with(value, dir, page, mods)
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
    armed: Option<Vec2>,
    grip: Grip,
    grip_norm: f64,
    last: Vec2,
    last_mods: Mods,
    mode: DragMode,
    at_detent: bool,
    /// Wheel travel not yet worth a whole step of a stepped value.
    notches: f64,
}

impl DragValueState {
    /// The hand's value while dragging: draw this over a model that rounds or lags.
    #[must_use]
    pub fn live(&self) -> Option<f64> {
        self.tx.live().copied()
    }

    /// Full live drag telemetry while a gesture is open (`None` at rest).
    #[must_use]
    pub fn drag_info(&self) -> Option<DragInfo> {
        let live = *self.tx.live()?;
        let anchor = *self.tx.before()?;
        Some(DragInfo {
            live,
            anchor,
            mode: self.mode,
            at_detent: self.at_detent,
        })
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
        let held = open || s.armed.is_some();
        let mut out = Vec::new();
        match *event {
            _ if held
                && (event.cancels()
                    || !self.enabled
                    || matches!(
                        event,
                        Event::Blur
                            | Event::Press {
                                button: Button::Secondary,
                                ..
                            }
                    )) =>
            {
                s.armed = None;
                if open {
                    s.tx.cancel(value, &mut out);
                }
            }
            _ if !self.enabled => return Flow::default(),
            Event::Press {
                pos,
                button: Button::Primary,
                clicks,
                mods,
            } => {
                if clicks == 2 || mods.alt && self.alt == AltClick::Reset {
                    s.armed = None;
                    s.tx.step(value, snap(self.default, 0), &mut out);
                    return Flow::used(out);
                }
                if mods.alt && self.alt == AltClick::Type {
                    s.armed = None;
                    return Flow::used(out);
                }
                let track = self.track(pos, g);
                if self.threshold > 0.0 && track.is_none() {
                    s.armed = Some(pos);
                    s.last = pos;
                    s.last_mods = mods;
                    s.mode = DragMode::from_mods(mods);
                    return Flow::used(out);
                }
                s.armed = None;
                s.tx.begin(*value, &mut out);
                s.last = pos;
                s.last_mods = mods;
                s.mode = DragMode::from_mods(mods);
                let start = snap(track.unwrap_or(*value), 0);
                s.grip = Grip::new(start);
                s.grip_norm = start;
                if let Some(at) = track {
                    let (landed, at_detent) = self.land_with_detent(at, mods);
                    s.at_detent = at_detent;
                    s.tx.preview(value, landed, &mut out);
                } else {
                    let (landed, at_detent) = self.land_with_detent(start, mods);
                    s.at_detent = at_detent && (landed - start).abs() <= 1e-6;
                }
            }
            Event::Move { pos, mods } if held => {
                if let Some(origin) = s.armed {
                    if distance(origin, pos) <= self.threshold {
                        return Flow::used(out);
                    }
                    s.armed = None;
                    s.tx.begin(*value, &mut out);
                    s.last = origin;
                    s.last_mods = mods;
                    s.mode = DragMode::from_mods(mods);
                    let start = snap(*value, 0);
                    s.grip = Grip::new(start);
                    s.grip_norm = start;
                    let (landed, at_detent) = self.land_with_detent(start, mods);
                    s.at_detent = at_detent && (landed - start).abs() <= 1e-6;
                }
                let mods_changed = mods != s.last_mods;
                let moved = if let Some(delta) = self.delta(s.last, pos, g) {
                    s.last = pos;
                    // A jumped track follows the pointer; a relative drag turns back at once.
                    let clamp = self.track(pos, g).is_none();
                    s.grip.drag(delta, self.extent(g), mods.shift, clamp)
                } else {
                    // Take the angle up again once the pointer is clear of the hub.
                    s.last = pos;
                    None
                };
                if let Some(at) = moved {
                    s.grip_norm = at;
                    s.last_mods = mods;
                    s.mode = DragMode::from_mods(mods);
                    let (landed, at_detent) = self.land_with_detent(at, mods);
                    s.at_detent = at_detent;
                    s.tx.preview(value, landed, &mut out);
                } else if mods_changed {
                    let snap_mods_changed =
                        mods.command() != s.last_mods.command() || mods.alt != s.last_mods.alt;
                    s.last_mods = mods;
                    s.mode = DragMode::from_mods(mods);
                    if snap_mods_changed {
                        let (landed, at_detent) = self.land_with_detent(s.grip_norm, mods);
                        s.at_detent = at_detent;
                        s.tx.preview(value, landed, &mut out);
                    }
                }
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if held => {
                s.armed = None;
                if open {
                    s.tx.commit(&mut out);
                }
            }
            Event::Wheel { delta, mods, .. } if self.wheel && !held => {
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
            Event::Key { press, .. } if !held && !self.is_shortcut(*value, press.mods) => {
                let next = match press.key {
                    Key::Up | Key::Right => self.stepped(*value, 1.0, press.mods),
                    Key::Down | Key::Left => self.stepped(*value, -1.0, press.mods),
                    Key::PageUp => self.page_stepped(*value, 1.0, press.mods),
                    Key::PageDown => self.page_stepped(*value, -1.0, press.mods),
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
        s.tx.is_open() || s.armed.is_some()
    }
}

#[cfg(test)]
mod tests {
    use morf::prelude::{A11y, Button, Buttons, Input, Mods, PointerInput, Rect, Vec2, block};

    use super::*;
    use crate::behavior::Cx;
    use crate::testing::{Bench, Recorder, centre};

    #[test]
    fn right_click_during_active_left_drag_cancels_and_restores_without_commit() {
        let drag = DragValue::vertical().throw(100.0);
        let g = Geometry::new(Rect::new(0.0, 0.0, 40.0, 40.0));
        let (mut state, mut value) = (DragValueState::default(), 0.5_f64);
        let mods = Mods::default();

        // Start left-drag and move upward to preview a new value.
        let begin = drag.event(
            &mut state,
            &mut value,
            &Event::press(Vec2::new(20.0, 20.0), Button::Primary, 1, mods),
            &g,
        );
        assert_eq!(begin.out, [Edit::Begin { before: 0.5 }]);
        let moved = drag.event(
            &mut state,
            &mut value,
            &Event::Move {
                pos: Vec2::new(20.0, -10.0),
                mods,
            },
            &g,
        );
        assert!(moved.consumed);
        assert!((value - 0.8).abs() < 1e-6);

        // Right-click while dragging cancels immediately and restores anchor value.
        let cancelled = drag.event(
            &mut state,
            &mut value,
            &Event::press(Vec2::new(20.0, -10.0), Button::Secondary, 1, mods),
            &g,
        );
        assert!(cancelled.consumed);
        assert_eq!(cancelled.out, [Edit::Cancel { restore: 0.5 }]);
        assert!((value - 0.5).abs() < 1e-6);
        assert!(!DragValue::is_open(&state));

        // Subsequent move and primary release do not re-edit or commit.
        let after_move = drag.event(
            &mut state,
            &mut value,
            &Event::Move {
                pos: Vec2::new(20.0, -40.0),
                mods,
            },
            &g,
        );
        assert!(!after_move.consumed);
        assert!(after_move.out.is_empty());
        let after_release = drag.event(
            &mut state,
            &mut value,
            &Event::Release {
                pos: Vec2::new(20.0, -40.0),
                button: Button::Primary,
                over: false,
                mods,
            },
            &g,
        );
        assert!(!after_release.consumed);
        assert!(after_release.out.is_empty());
        assert!((value - 0.5).abs() < 1e-6);
    }

    #[test]
    fn idle_right_click_is_ignored_so_param_menu_remains_unobstructed() {
        let drag = DragValue::vertical().throw(100.0);
        let g = Geometry::new(Rect::new(0.0, 0.0, 40.0, 40.0));
        let (mut state, mut value) = (DragValueState::default(), 0.4_f64);
        let mods = Mods::default();

        let press = drag.event(
            &mut state,
            &mut value,
            &Event::press(Vec2::new(20.0, 20.0), Button::Secondary, 1, mods),
            &g,
        );
        assert!(!press.consumed, "idle right-click must not be consumed");
        assert!(press.out.is_empty());
        assert!(!DragValue::is_open(&state));
        assert!((value - 0.4).abs() < 1e-6);
    }

    #[test]
    fn cx_value_cancels_active_drag_on_off_target_right_click() {
        let mut bench = Bench::new((160.0, 160.0));
        let mut rec = Recorder::new("knob", 0.5);
        let drag = DragValue::vertical().throw(100.0);
        let step = |bench: &mut Bench, input: Input, rec: &mut Recorder| {
            bench.frame(input, &mut |ui| {
                let _ = Cx::new(ui).value(rec, &drag);
                block(40.0, 40.0)
                    .control(A11y::new("Knob", "slider"))
                    .id("knob")
            });
        };

        step(&mut bench, Input::default(), &mut rec);
        let c = centre(bench.rect("knob"));
        let off_knob = Vec2::new(c.x, c.y + 60.0);

        // Press primary on knob, drag off knob, then press secondary while primary is still down.
        step(
            &mut bench,
            PointerInput {
                pos: Some(c),
                down: Buttons::PRIMARY,
                pressed: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
            &mut rec,
        );
        step(
            &mut bench,
            PointerInput {
                pos: Some(off_knob),
                down: Buttons::PRIMARY,
                ..PointerInput::default()
            }
            .into(),
            &mut rec,
        );
        assert!(rec.norm < 0.2, "dragged downward should lower value");

        step(
            &mut bench,
            PointerInput {
                pos: Some(off_knob),
                down: Buttons::PRIMARY | Buttons::SECONDARY,
                pressed: Some(Button::Secondary),
                ..PointerInput::default()
            }
            .into(),
            &mut rec,
        );
        assert!(
            (rec.norm - 0.5).abs() < 1e-6,
            "right-click must restore anchor"
        );

        // Releasing both buttons must leave the restored value intact with balanced brackets.
        step(
            &mut bench,
            PointerInput {
                pos: Some(off_knob),
                down: Buttons::PRIMARY,
                released: Some(Button::Secondary),
                ..PointerInput::default()
            }
            .into(),
            &mut rec,
        );
        step(
            &mut bench,
            PointerInput {
                pos: Some(off_knob),
                down: Buttons::NONE,
                released: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
            &mut rec,
        );
        assert!((rec.norm - 0.5).abs() < 1e-6);
        assert!(rec.bracketed());
    }
}
