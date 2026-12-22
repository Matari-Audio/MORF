//! What a control edits, and the one gesture driver that edits it: every kit control opens one
//! `begin` on press, `set`s while held and `end`s on release, so a host sees whole gestures.

use std::borrow::Cow;

use morf::prelude::FINE_DRAG;
use morf::{Edit, Id, Key, Ui};

use crate::tokens::Tone;
use crate::value_core::{
    AnimSet, FINE_DRAG_SCALE, mod_reach_bounds, mod_reach_live_span, mod_span, ranged_to_norm,
};
pub use crate::value_core::{Grip, GripEffect, GripEvent, Polarity, snap, step_grip};

const _: () = assert!(FINE_DRAG_SCALE == FINE_DRAG);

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
    /// Ordered `(lo, hi)` modulation span starting from `norm`, or `None` if empty or `NaN`.
    #[must_use]
    pub fn span(self, norm: f32) -> Option<(f32, f32)> {
        mod_span(norm, self.delta)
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
        mod_reach_bounds(self.lo, self.hi)
    }
    #[must_use]
    pub fn live_span(self, norm: f32) -> Option<((f32, f32), bool)> {
        mod_reach_live_span(self.live, norm)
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
    /// The normalized value typed `text` stands for, `None` when it is not one. A value that reads
    /// back its own [`Value::text`] can be edited in place.
    fn parse(&self, _text: &str) -> Option<f64> {
        None
    }
    fn begin(&mut self);
    fn set(&mut self, norm: f64);
    fn end(&mut self);
}

/// So a control takes `params.bind(P::Gain)` and `&mut params.bind(P::Gain)` alike.
impl<V: Value + ?Sized> Value for &mut V {
    fn id(&self) -> String {
        (**self).id()
    }
    fn name(&self) -> String {
        (**self).name()
    }
    fn hit_id(&self) -> Id {
        (**self).hit_id()
    }
    fn label(&self) -> Cow<'static, str> {
        (**self).label()
    }
    fn norm(&self) -> f64 {
        (**self).norm()
    }
    fn default_norm(&self) -> f64 {
        (**self).default_norm()
    }
    fn bipolar(&self) -> bool {
        (**self).bipolar()
    }
    fn steps(&self) -> usize {
        (**self).steps()
    }
    fn text(&self) -> String {
        (**self).text()
    }
    fn parse(&self, text: &str) -> Option<f64> {
        (**self).parse(text)
    }
    fn begin(&mut self) {
        (**self).begin();
    }
    fn set(&mut self, norm: f64) {
        (**self).set(norm);
    }
    fn end(&mut self) {
        (**self).end();
    }
}

/// A store of values addressed by key, so a list of keys can declare a whole row of controls.
/// Plugin params are one (feature `moose`); a slice of values is one, keyed by index.
pub trait Values<K> {
    fn value(&mut self, key: K) -> impl Value;
}

/// # Panics
/// `value` panics when the index is past the end, as indexing does.
impl<V: Value> Values<usize> for [V] {
    fn value(&mut self, key: usize) -> impl Value {
        &mut self[key]
    }
}

impl<V: Value, const N: usize> Values<usize> for [V; N] {
    fn value(&mut self, key: usize) -> impl Value {
        &mut self[key]
    }
}

/// Something on or off: a `bool`, or any [`Value`] as one whole gesture per flip.
pub trait Switch {
    fn is_on(&self) -> bool;
    fn set_on(&mut self, on: bool);
}

impl Switch for bool {
    fn is_on(&self) -> bool {
        *self
    }
    fn set_on(&mut self, on: bool) {
        *self = on;
    }
}

impl<V: Value> Switch for V {
    fn is_on(&self) -> bool {
        self.norm() >= 0.5
    }
    fn set_on(&mut self, on: bool) {
        commit(self, if on { 1.0 } else { 0.0 });
    }
}

/// A whole gesture that moves `v` to `norm`: begin, set, end.
pub fn commit(v: &mut impl Value, norm: f64) {
    v.begin();
    v.set(norm);
    v.end();
}

/// Executes a [`GripEffect`] against a [`Value`].
pub fn apply_grip_effect(effect: GripEffect, v: &mut impl Value) {
    match effect {
        GripEffect::None => {}
        GripEffect::Commit(n) => commit(v, n),
        GripEffect::Begin { set } => {
            v.begin();
            if let Some(n) = set {
                v.set(n);
            }
        }
        GripEffect::Restart { set } => {
            v.end();
            v.begin();
            if let Some(n) = set {
                v.set(n);
            }
        }
        GripEffect::EndThenCommit(n) => {
            v.end();
            commit(v, n);
        }
        GripEffect::Set(n) => v.set(n),
        GripEffect::End => v.end(),
    }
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
    /// Maps `plain` into normalized `[0.0, 1.0]`. Total on all inputs: non-finite bounds or
    /// degenerate ranges (`lo >= hi`) return `0.0`, `NaN`/`-inf` return `0.0`, `+inf` returns `1.0`.
    #[must_use]
    pub fn to_norm(&self, plain: f32) -> f64 {
        ranged_to_norm(plain, self.lo, self.hi)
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
    fn parse(&self, text: &str) -> Option<f64> {
        let text = text.trim();
        let number = text.strip_suffix(self.unit.trim()).unwrap_or(text).trim();
        let plain: f32 = number.replace(',', ".").parse().ok()?;
        plain.is_finite().then(|| self.to_norm(plain))
    }
    fn begin(&mut self) {}
    fn set(&mut self, norm: f64) {
        if !self.lo.is_finite() || !self.hi.is_finite() || self.hi <= self.lo {
            return;
        }
        let n = snap(norm, 0);
        let lo = f64::from(self.lo);
        let hi = f64::from(self.hi);
        *self.value = (lo + n * (hi - lo)) as f32;
    }
    fn end(&mut self) {}
}

/// Which pointer travel moves a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy)]
enum Throw {
    Rect { axis: Axis, jump: bool },
    Px { px: f32, diagonal: bool },
}

#[derive(Default)]
struct ActiveGrips(AnimSet<Id, Grip, 16>);

fn drive_throw(ui: &mut Ui, v: &mut impl Value, throw: Throw) -> f64 {
    let key = v.hit_id();
    let edit = ui.edit(key);
    let held = ui
        .local::<ActiveGrips>(Id::default())
        .0
        .get(key)
        .unwrap_or(Grip::Idle);
    if edit.is_none() && !held.is_dragging() && !ui.focused(key) {
        return v.norm();
    }
    let (extent, delta_px, jump_norm, clamp_overshoot) = match throw {
        Throw::Rect { axis, jump } => {
            let ext = ui
                .rect(key)
                .map_or(1.0, |r| if axis == Axis::Vertical { r.h } else { r.w })
                .max(1.0);
            let jump_n = ui.local_pos(key).filter(|_| jump).map(|p| {
                f64::from(if axis == Axis::Vertical {
                    1.0 - p.y / ext
                } else {
                    p.x / ext
                })
            });
            let d = ui.drag_delta_px(key);
            let px = if axis == Axis::Vertical { -d.y } else { d.x };
            (ext, px, jump_n, !jump)
        }
        Throw::Px { px, diagonal } => {
            let d = ui.drag_delta_px(key);
            let delta = if diagonal { d.x - d.y } else { -d.y };
            (px.max(1.0), delta, None, true)
        }
    };
    let steps = v.steps();
    let mut grip = held;
    if edit == Some(Edit::Begin) {
        let ev = if ui.double_click(key) {
            GripEvent::DoubleClick {
                default: v.default_norm(),
            }
        } else if ui.mods().alt {
            GripEvent::Reset {
                default: v.default_norm(),
            }
        } else {
            GripEvent::Begin {
                current: v.norm(),
                jump: jump_norm,
                steps,
            }
        };
        let (next, eff) = step_grip(grip, ev);
        grip = next;
        apply_grip_effect(eff, v);
    }
    if grip.is_dragging() {
        let (next, eff) = step_grip(
            grip,
            GripEvent::Drag {
                delta_px,
                extent,
                fine: ui.mods().shift,
                clamp: clamp_overshoot,
                steps,
            },
        );
        grip = next;
        apply_grip_effect(eff, v);
    } else if ui.focused(key) {
        let step = if steps > 0 { 1.0 / steps as f64 } else { 0.05 };
        let key_len = ui.keys().len();
        for i in 0..key_len {
            let k = ui.keys()[i];
            let fine = if k.mods.shift && steps == 0 { 0.1 } else { 1.0 };
            let target = match k.key {
                Key::Up | Key::Right => v.norm() + step * fine,
                Key::Down | Key::Left => v.norm() - step * fine,
                Key::Home => 0.0,
                Key::End => 1.0,
                _ => continue,
            };
            let (next, eff) = step_grip(grip, GripEvent::Key { target, steps });
            grip = next;
            apply_grip_effect(eff, v);
        }
    }
    let shown = grip.shown(v.norm());
    // A held grip whose control is no longer active lost its `Edit::End`: `Ui::cancel` (window
    // close, `View::cancel`) pushes it between frames and the next frame clears it unread.
    let orphaned = grip.is_dragging() && edit != Some(Edit::Begin) && !ui.active(key);
    if edit == Some(Edit::End) || orphaned {
        let ev = if orphaned {
            GripEvent::Orphan
        } else {
            GripEvent::End
        };
        let (next, eff) = step_grip(grip, ev);
        grip = next;
        apply_grip_effect(eff, v);
    }
    if grip != held {
        let set = &mut ui.local::<ActiveGrips>(Id::default()).0;
        if grip.is_dragging() {
            set.insert(key, grip);
        } else {
            let _ = set.remove(key);
        }
    }
    shown
}

/// Drives `v` from the pointer and keys on its control: a press opens one gesture, travel along
/// `axis` moves it by travel over the control's extent (Shift: [`FINE_DRAG`]), a double-click or
/// `Alt`-click restores the default, the release ends it, and each arrow, Home or End key is one
/// gesture. `jump` moves the value to the pressed point first; when `jump` is `false`, travel is
/// clamped to `[0.0, 1.0]` so reversing after an overshoot responds immediately without dead-zone.
/// Returns the value to draw: the hand's while held, the value's own otherwise.
pub fn drive(ui: &mut Ui, v: &mut impl Value, axis: Axis, jump: bool) -> f64 {
    drive_throw(ui, v, Throw::Rect { axis, jump })
}

/// Drives a rotary or fixed-throw control `v` over `throw_px` pixels of pointer travel rather than
/// the widget's bounding rect height: when `diagonal` is `true`, both rightward (`+d.x`) and upward
/// (`-d.y`) pointer motion increase the value (`px = d.x - d.y`), Shift scales travel by
/// [`FINE_DRAG`], double-click or `Alt`-click restores [`Value::default_norm`], travel is clamped
/// to `[0.0, 1.0]` so reversing after an overshoot has zero dead-zone, and focused arrow/Home/End
/// keys step in whole gestures.
pub fn drive_travel(ui: &mut Ui, v: &mut impl Value, throw_px: f32, diagonal: bool) -> f64 {
    drive_throw(
        ui,
        v,
        Throw::Px {
            px: throw_px,
            diagonal,
        },
    )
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
    use crate::value_core::clamp_travel;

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
