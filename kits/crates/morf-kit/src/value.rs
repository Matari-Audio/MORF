//! What a control edits, and the one gesture driver that edits it: every kit control opens one
//! `begin` on press, `set`s while held and `end`s on release, so a host sees whole gestures.

use std::borrow::Cow;

use morf::prelude::FINE_DRAG;
use morf::{Edit, Id, Key, Ui};

use crate::tokens::Tone;

/// How a control's active span originates: from the minimum (`0.0`) or from centre (`0.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Polarity {
    /// Active span runs `0.0 -> norm`.
    #[default]
    Unipolar,
    /// Active span runs `0.5 -> norm` (either side of centre).
    Bipolar,
}

impl Polarity {
    /// Neutral origin in normalized `0..=1` space (`0.0` unipolar, `0.5` bipolar).
    #[must_use]
    pub const fn origin(self) -> f32 {
        match self {
            Self::Unipolar => 0.0,
            Self::Bipolar => 0.5,
        }
    }

    /// Ordered `(lo, hi)` active span in `0..=1` for `norm`.
    #[must_use]
    pub fn span(self, norm: f32) -> (f32, f32) {
        let n = norm.clamp(0.0, 1.0);
        let o = self.origin();
        (o.min(n), o.max(n))
    }

    /// Whether `norm` lies on the negative side of [`Self::origin`].
    #[must_use]
    pub fn is_negative(self, norm: f32) -> bool {
        self == Self::Bipolar && norm < 0.5
    }
}

/// Optional modulation range layered over a control's normalized value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModSpan {
    /// Signed modulation delta in normalized units (`-1.0..=1.0`).
    pub delta: f32,
    /// Colour role override; `None` uses `Tokens::chrome.mod_tone`.
    pub tone: Option<Tone>,
}

impl ModSpan {
    #[must_use]
    pub const fn new(delta: f32) -> Self {
        Self { delta, tone: None }
    }
    #[must_use]
    pub const fn with_tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }
    /// Ordered `(lo, hi)` modulation span starting from `norm`, or `None` if empty.
    #[must_use]
    pub fn span(self, norm: f32) -> Option<(f32, f32)> {
        let a = norm.clamp(0.0, 1.0);
        let b = (a + self.delta).clamp(0.0, 1.0);
        ((b - a).abs() > 1e-4).then(|| (a.min(b), a.max(b)))
    }
}

/// Multi-route modulation reach `(lo..=hi)` plus an optional instantaneous `live` position in
/// normalized `0..=1` space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModReach {
    pub lo: f32,
    pub hi: f32,
    pub live: Option<f32>,
    pub tone: Option<Tone>,
    /// Optional explicit modulation colour; overrides `tone` when set.
    pub color: Option<morf::prelude::Color>,
}

impl ModReach {
    #[must_use]
    pub const fn new(lo: f32, hi: f32) -> Self {
        Self {
            lo,
            hi,
            live: None,
            tone: None,
            color: None,
        }
    }
    #[must_use]
    pub const fn with_color(mut self, color: morf::prelude::Color) -> Self {
        self.color = Some(color);
        self
    }
    #[must_use]
    pub const fn with_live(mut self, live: Option<f32>) -> Self {
        self.live = live;
        self
    }
    #[must_use]
    pub const fn with_tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }
    #[must_use]
    pub fn bounds(self) -> Option<(f32, f32)> {
        let a = self.lo.clamp(0.0, 1.0);
        let b = self.hi.clamp(0.0, 1.0);
        let (lo, hi) = (a.min(b), a.max(b));
        (hi - lo > 1e-4).then_some((lo, hi))
    }
    #[must_use]
    pub fn live_span(self, norm: f32) -> Option<((f32, f32), bool)> {
        let a = norm.clamp(0.0, 1.0);
        let b = self.live?.clamp(0.0, 1.0);
        ((b - a).abs() > 1e-4).then(|| ((a.min(b), a.max(b)), b < a))
    }
}

/// A value a control edits, normalized to `0..=1`.
pub trait Value {
    /// The control's hit id.
    fn id(&self) -> String;
    /// The accessible name.
    fn name(&self) -> String;
    /// [`Value::id`] interned: what controls use. Override it to return a kept copy, so a frame makes no string.
    fn hit_id(&self) -> Id {
        Id::from(self.id())
    }
    /// [`Value::name`] as controls read it, only to show it or for an accessibility client
    /// ([`Ui::accessibility`]). Override it to lend a `'static` name without copying.
    fn label(&self) -> Cow<'static, str> {
        Cow::Owned(self.name())
    }
    fn norm(&self) -> f64;
    fn default_norm(&self) -> f64 {
        0.0
    }
    /// Whether this value is bipolar (centres at `0.5`, sweeping/filling either side of centre).
    fn bipolar(&self) -> bool {
        false
    }
    /// Discrete positions past the first: 0 is continuous, 1 a switch, `n` an `n + 1`-way choice.
    fn steps(&self) -> usize {
        0
    }
    /// The value as text, unit included.
    fn text(&self) -> String;
    fn begin(&mut self);
    fn set(&mut self, norm: f64);
    fn end(&mut self);
}

/// Snaps `norm` to the nearest of `steps + 1` positions; continuous when `steps` is 0.
#[must_use]
pub fn snap(norm: f64, steps: usize) -> f64 {
    let n = norm.clamp(0.0, 1.0);
    if steps == 0 {
        n
    } else {
        (n * steps as f64).round() / steps as f64
    }
}

/// A whole gesture that moves `v` to `norm`: begin, set, end.
pub fn commit(v: &mut impl Value, norm: f64) {
    v.begin();
    v.set(norm);
    v.end();
}

/// A plain `f32` over `lo..=hi`, for a control bound to editor state rather than a host param.
#[derive(Debug)]
pub struct Ranged<'a> {
    id: Id,
    name: Cow<'static, str>,
    value: &'a mut f32,
    lo: f32,
    hi: f32,
    default: f32,
    bipolar: Option<bool>,
    steps: usize,
    unit: &'static str,
}

impl<'a> Ranged<'a> {
    pub fn new(
        id: impl Into<Id>,
        value: &'a mut f32,
        range: std::ops::RangeInclusive<f32>,
    ) -> Self {
        let (lo, hi) = (*range.start(), *range.end());
        let id = id.into();
        Self {
            name: Cow::Borrowed(id.as_str()),
            id,
            value,
            lo,
            hi,
            default: lo,
            bipolar: None,
            steps: 0,
            unit: "",
        }
    }
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Cow::Owned(name.into());
        self
    }
    #[must_use]
    pub fn default(mut self, plain: f32) -> Self {
        self.default = plain;
        self
    }
    #[must_use]
    pub fn bipolar(mut self, bipolar: bool) -> Self {
        self.bipolar = Some(bipolar);
        self
    }
    #[must_use]
    pub fn steps(mut self, steps: usize) -> Self {
        self.steps = steps;
        self
    }
    #[must_use]
    pub fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        self
    }
    fn to_norm(&self, plain: f32) -> f64 {
        f64::from((plain - self.lo) / (self.hi - self.lo).max(f32::EPSILON)).clamp(0.0, 1.0)
    }
}

impl Value for Ranged<'_> {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.name.clone().into_owned()
    }
    fn hit_id(&self) -> Id {
        self.id
    }
    fn label(&self) -> Cow<'static, str> {
        self.name.clone()
    }
    fn norm(&self) -> f64 {
        self.to_norm(*self.value)
    }
    fn default_norm(&self) -> f64 {
        self.to_norm(self.default)
    }
    fn bipolar(&self) -> bool {
        self.bipolar.unwrap_or(self.lo < 0.0 && self.hi > 0.0)
    }
    fn steps(&self) -> usize {
        self.steps
    }
    fn text(&self) -> String {
        format!("{:.1}{}", self.value, self.unit)
    }
    fn begin(&mut self) {}
    fn set(&mut self, norm: f64) {
        *self.value = self.lo + norm as f32 * (self.hi - self.lo);
    }
    fn end(&mut self) {}
}

/// Which pointer travel moves a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Grip {
    base: Option<f64>,
    travel: f32,
    last: f64,
}

#[derive(Default)]
struct ActiveGrips {
    items: Vec<(Id, Grip)>,
}

fn clamp_travel(travel: f32, base: f64, extent: f32) -> f32 {
    if !extent.is_finite() || extent <= 0.0 || !travel.is_finite() {
        return 0.0;
    }
    let b = if base.is_finite() {
        base.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    travel.clamp(-b * extent, (1.0 - b) * extent)
}

/// Drives `v` from the pointer and keys on its control: a press opens one gesture, travel along
/// `axis` moves it by travel over the control's extent (Shift: [`FINE_DRAG`]), a double-click or
/// `Alt`-click restores the default, the release ends it, and each arrow, Home or End key is one
/// gesture. `jump` moves the value to the pressed point first; when `jump` is `false`, travel is
/// clamped to `[0.0, 1.0]` so reversing after an overshoot responds immediately without dead-zone.
/// Returns the value to draw: the hand's while held, the value's own otherwise.
pub fn drive(ui: &mut Ui, v: &mut impl Value, axis: Axis, jump: bool) -> f64 {
    let key = v.hit_id();
    let edit = ui.edit(key);
    let held = {
        let items = &ui.local::<ActiveGrips>(Id::default()).items;
        if items.is_empty() {
            Grip::default()
        } else {
            items
                .iter()
                .find(|&&(id, _)| id == key)
                .map_or(Grip::default(), |&(_, g)| g)
        }
    };
    if edit.is_none() && held.base.is_none() && !ui.focused(key) {
        return v.norm();
    }
    let rect = ui.rect(key);
    let extent = rect
        .map_or(1.0, |r| if axis == Axis::Vertical { r.h } else { r.w })
        .max(1.0);
    let steps = v.steps();
    let mut grip = held;
    if edit == Some(Edit::Begin) {
        if grip.base.take().is_some() {
            v.end();
        }
        if ui.double_click(key) || ui.mods().alt {
            commit(v, v.default_norm());
            grip = Grip::default();
        } else {
            v.begin();
            let pressed = ui.local_pos(key).filter(|_| jump).map(|p| {
                f64::from(if axis == Axis::Vertical {
                    1.0 - p.y / extent
                } else {
                    p.x / extent
                })
            });
            let start = pressed.map_or_else(|| v.norm(), |n| snap(n, steps));
            if (start - v.norm()).abs() > f64::EPSILON {
                v.set(start);
            }
            grip = Grip {
                base: Some(start),
                travel: 0.0,
                last: start,
            };
        }
    }
    if let Some(base) = grip.base {
        let d = ui.drag_delta_px(key);
        let px = if axis == Axis::Vertical { -d.y } else { d.x };
        if px != 0.0 {
            grip.travel += px * if ui.mods().shift { FINE_DRAG } else { 1.0 };
            if !jump {
                grip.travel = clamp_travel(grip.travel, base, extent);
            }
            let next = snap(base + f64::from(grip.travel / extent), steps);
            if (next - grip.last).abs() > f64::EPSILON {
                v.set(next);
                grip.last = next;
            }
        }
    } else if ui.focused(key) {
        let step = if steps > 0 { 1.0 / steps as f64 } else { 0.05 };
        let keys: Vec<_> = ui.keys().to_vec();
        for k in keys {
            let fine = if k.mods.shift && steps == 0 { 0.1 } else { 1.0 };
            let next = match k.key {
                Key::Up | Key::Right => v.norm() + step * fine,
                Key::Down | Key::Left => v.norm() - step * fine,
                Key::Home => 0.0,
                Key::End => 1.0,
                _ => continue,
            };
            commit(v, snap(next, steps));
        }
    }
    let shown = if grip.base.is_some() {
        grip.last
    } else {
        v.norm()
    };
    // A held grip whose control is no longer active lost its `Edit::End`: `Ui::cancel` (window
    // close, `View::cancel`) pushes it between frames and the next frame clears it unread.
    let orphaned = grip.base.is_some() && edit != Some(Edit::Begin) && !ui.active(key);
    if (edit == Some(Edit::End) || orphaned) && grip.base.take().is_some() {
        v.end();
    }
    if grip != held {
        let items = &mut ui.local::<ActiveGrips>(Id::default()).items;
        if grip.base.is_none() {
            if let Some(i) = items.iter().position(|&(id, _)| id == key) {
                items.swap_remove(i);
            }
        } else if let Some(entry) = items.iter_mut().find(|(id, _)| *id == key) {
            entry.1 = grip;
        } else {
            items.push((key, grip));
        }
    }
    shown
}

/// Drives a rotary or fixed-throw control `v` over `throw_px` pixels of pointer travel rather than
/// the widget's bounding rect height: when `diagonal` is `true`, both rightward (`+d.x`) and upward
/// (`-d.y`) pointer motion increase the value (`px = d.x - d.y`), Shift scales travel by
/// [`FINE_DRAG`], double-click or `Alt`-click restores [`Value::default_norm`], travel is clamped
/// to `[0.0, 1.0]` so reversing after an overshoot has zero dead-zone, and focused arrow/Home/End
/// keys step in whole gestures.
pub fn drive_travel(ui: &mut Ui, v: &mut impl Value, throw_px: f32, diagonal: bool) -> f64 {
    let key = v.hit_id();
    let edit = ui.edit(key);
    let held = {
        let items = &ui.local::<ActiveGrips>(Id::default()).items;
        if items.is_empty() {
            Grip::default()
        } else {
            items
                .iter()
                .find(|&&(id, _)| id == key)
                .map_or(Grip::default(), |&(_, g)| g)
        }
    };
    if edit.is_none() && held.base.is_none() && !ui.focused(key) {
        return v.norm();
    }
    let extent = throw_px.max(1.0);
    let steps = v.steps();
    let mut grip = held;
    if edit == Some(Edit::Begin) {
        if grip.base.take().is_some() {
            v.end();
        }
        if ui.double_click(key) || ui.mods().alt {
            commit(v, v.default_norm());
            grip = Grip::default();
        } else {
            v.begin();
            let start = v.norm();
            grip = Grip {
                base: Some(start),
                travel: 0.0,
                last: start,
            };
        }
    }
    if let Some(base) = grip.base {
        let d = ui.drag_delta_px(key);
        let px = if diagonal { d.x - d.y } else { -d.y };
        if px != 0.0 {
            grip.travel = clamp_travel(
                grip.travel + px * if ui.mods().shift { FINE_DRAG } else { 1.0 },
                base,
                extent,
            );
            let next = snap(base + f64::from(grip.travel / extent), steps);
            if (next - grip.last).abs() > f64::EPSILON {
                v.set(next);
                grip.last = next;
            }
        }
    } else if ui.focused(key) {
        let step = if steps > 0 { 1.0 / steps as f64 } else { 0.05 };
        let keys: Vec<_> = ui.keys().to_vec();
        for k in keys {
            let fine = if k.mods.shift && steps == 0 { 0.1 } else { 1.0 };
            let next = match k.key {
                Key::Up | Key::Right => v.norm() + step * fine,
                Key::Down | Key::Left => v.norm() - step * fine,
                Key::Home => 0.0,
                Key::End => 1.0,
                _ => continue,
            };
            commit(v, snap(next, steps));
        }
    }
    let shown = if grip.base.is_some() {
        grip.last
    } else {
        v.norm()
    };
    let orphaned = grip.base.is_some() && edit != Some(Edit::Begin) && !ui.active(key);
    if (edit == Some(Edit::End) || orphaned) && grip.base.take().is_some() {
        v.end();
    }
    if grip != held {
        let items = &mut ui.local::<ActiveGrips>(Id::default()).items;
        if grip.base.is_none() {
            if let Some(i) = items.iter().position(|&(id, _)| id == key) {
                items.swap_remove(i);
            }
        } else if let Some(entry) = items.iter_mut().find(|(id, _)| *id == key) {
            entry.1 = grip;
        } else {
            items.push((key, grip));
        }
    }
    shown
}

/// Whether the control `id` was activated this frame: clicked, or unmodified Enter/Space while
/// keyboard-focused (`Ui::focus_visible`).
#[must_use]
pub fn activated(ui: &Ui, id: impl Into<Id>) -> bool {
    let id = id.into();
    ui.clicked(id)
        || (ui.focus_visible(id)
            && ui.keys().iter().any(|k| {
                matches!(k.key, Key::Enter | Key::Space)
                    && !k.mods.ctrl
                    && !k.mods.alt
                    && !k.mods.meta
            }))
}

/// A whole-gesture flip of a switch value on activation; returns whether it is on.
pub fn flip(ui: &Ui, v: &mut impl Value) -> bool {
    let on = v.norm() >= 0.5;
    if activated(ui, v.hit_id()) {
        commit(v, if on { 0.0 } else { 1.0 });
        return !on;
    }
    on
}

/// A whole-gesture step of a stepped value to its next position on activation; returns the step.
pub fn cycle(ui: &Ui, v: &mut impl Value) -> usize {
    let steps = v.steps().max(1);
    let step = (v.norm() * steps as f64).round() as usize;
    if !activated(ui, v.hit_id()) {
        return step;
    }
    let next = (step + 1) % (steps + 1);
    commit(v, next as f64 / steps as f64);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_travel_guards_non_finite_and_non_positive_inputs() {
        assert_eq!(clamp_travel(10.0, 0.5, f32::INFINITY), 0.0);
        assert_eq!(clamp_travel(10.0, 0.0, f32::INFINITY), 0.0);
        assert_eq!(clamp_travel(10.0, 0.5, f32::NAN), 0.0);
        assert_eq!(clamp_travel(10.0, 0.5, 0.0), 0.0);
        assert_eq!(clamp_travel(10.0, 0.5, -10.0), 0.0);
        assert_eq!(clamp_travel(f32::NAN, 0.5, 160.0), 0.0);
        assert_eq!(clamp_travel(f32::INFINITY, 0.5, 160.0), 0.0);
        assert!((clamp_travel(200.0, 0.8, 160.0) - 32.0).abs() < 1e-4);
        assert!((clamp_travel(-200.0, 0.2, 160.0) + 32.0).abs() < 1e-4);
    }
}
