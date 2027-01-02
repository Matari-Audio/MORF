//! What a control edits, and the one gesture driver that edits it: every kit control opens one
//! `begin` on press, `set`s while held and `end`s on release, so a host sees whole gestures.

use std::any::TypeId;
use std::borrow::Cow;

use morf::prelude::{FINE_DRAG, Mods};
use morf::{Axis, Id, Key, Ui};

use crate::behavior::{Cx, DragValue};
use crate::snap::SnapMode;
use crate::tokens::Tone;
use crate::value_core::{
    FINE_DRAG_SCALE, mod_reach_bounds, mod_reach_live_span, mod_span, ranged_to_norm,
};
pub use crate::value_core::{Polarity, snap};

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

/// Stable identity for an active [`Value`] binding: distinguishes both stores of the same
/// parameter type and distinct items bound to the same element id across frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BindingKey {
    pub kind: TypeId,
    pub store: u64,
    pub item: u64,
}

#[cfg(feature = "moose")]
struct MooseParamStore;

#[cfg(feature = "moose")]
impl BindingKey {
    /// Identity for a `moose_morf::Params` gesture keyed by its monotonic `store_id` and
    /// `param_index`.
    #[must_use]
    pub(crate) fn moose(store_id: u64, param_index: u64) -> Self {
        Self {
            kind: TypeId::of::<MooseParamStore>(),
            store: store_id,
            item: param_index,
        }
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
    /// Optional human-readable description shown in tooltips or status strips.
    fn description(&self) -> Cow<'static, str> {
        Cow::Borrowed("")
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
    /// Formats an arbitrary normalized `0..=1` position without mutating the value, or `None`
    /// when only the live value can be formatted.
    fn format_at(&self, _norm: f64) -> Option<String> {
        None
    }
    /// Optional widest representative text sample for dynamic readout width reservation.
    fn widest_text(&self) -> Option<Cow<'static, str>> {
        None
    }
    /// Normalized `0..=1` coarse snap tick marks to paint along the control track/arc.
    fn snap_ticks(&self) -> Option<Cow<'_, [f32]>> {
        None
    }
    /// Normalized `0..=1` resting detent positions to mark along the control track/arc.
    fn detents(&self) -> Option<Cow<'_, [f32]>> {
        None
    }
    /// Whether [`Value::parse`] accepts typed input (allows controls to skip probing `parse`
    /// every idle frame).
    fn can_parse(&self) -> bool {
        true
    }
    /// The normalized value typed `text` stands for, `None` when it is not one. A value that reads
    /// back its own [`Value::text`] can be edited in place.
    fn parse(&self, _text: &str) -> Option<f64> {
        None
    }
    /// Where a hand at `norm` puts the value: detents, or a grid while a modifier is held. `None`
    /// is just there. The drag keeps its own unrounded place, so a snap never traps it.
    fn snapped(&self, _norm: f64, _mods: Mods) -> Option<f64> {
        None
    }
    /// Like [`Value::snapped`], also reporting whether a resting detent or coarse grid produced
    /// the snap.
    fn snapped_detail(&self, norm: f64, mods: Mods) -> Option<(f64, SnapMode)> {
        self.snapped(norm, mods).map(|n| {
            let mode = if mods.command() {
                SnapMode::Grid
            } else {
                SnapMode::Detent
            };
            (n, mode)
        })
    }
    fn begin(&mut self);
    fn set(&mut self, norm: f64);
    fn end(&mut self);

    /// Optional identity distinguishing both the backing store and the bound item. When a
    /// different binding reuses the same element id mid-drag, the previous edit is closed before
    /// the new binding starts.
    fn binding_key(&self) -> Option<BindingKey> {
        None
    }

    /// Optional `'static` terminal closer invoked if an open gesture on this value is orphaned
    /// (for example when its control unmounts mid-drag or the `Ui` is torn down).
    fn orphan_closer(&self) -> Option<Box<dyn FnOnce()>> {
        None
    }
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
    fn description(&self) -> Cow<'static, str> {
        (**self).description()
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
    fn format_at(&self, norm: f64) -> Option<String> {
        (**self).format_at(norm)
    }
    fn widest_text(&self) -> Option<Cow<'static, str>> {
        (**self).widest_text()
    }
    fn snap_ticks(&self) -> Option<Cow<'_, [f32]>> {
        (**self).snap_ticks()
    }
    fn detents(&self) -> Option<Cow<'_, [f32]>> {
        (**self).detents()
    }
    fn can_parse(&self) -> bool {
        (**self).can_parse()
    }
    fn parse(&self, text: &str) -> Option<f64> {
        (**self).parse(text)
    }
    fn snapped(&self, norm: f64, mods: Mods) -> Option<f64> {
        (**self).snapped(norm, mods)
    }
    fn snapped_detail(&self, norm: f64, mods: Mods) -> Option<(f64, SnapMode)> {
        (**self).snapped_detail(norm, mods)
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
    fn binding_key(&self) -> Option<BindingKey> {
        (**self).binding_key()
    }
    fn orphan_closer(&self) -> Option<Box<dyn FnOnce()>> {
        (**self).orphan_closer()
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
    fn format_at(&self, norm: f64) -> Option<String> {
        if !self.lo.is_finite() || !self.hi.is_finite() || self.hi <= self.lo {
            return None;
        }
        let n = snap(norm, 0);
        let plain = f64::from(self.lo) + n * (f64::from(self.hi) - f64::from(self.lo));
        Some(format!("{plain:.1}{}", self.unit))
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

/// A plain `bool` bound to a toggle or switch control as a [`Value`] (`steps() == 1`), for local
/// editor state rather than a host parameter.
#[derive(Debug)]
pub struct BoolValue<'a> {
    id: Id,
    name: Cow<'static, str>,
    description: Cow<'static, str>,
    value: &'a mut bool,
    default: bool,
    off_text: Cow<'static, str>,
    on_text: Cow<'static, str>,
    changed: bool,
}

impl<'a> BoolValue<'a> {
    /// Creates a boolean value adapter defaulting to `default = false` and `"Off"` / `"On"` text.
    #[must_use]
    pub fn new(id: impl Into<Id>, value: &'a mut bool) -> Self {
        let id = id.into();
        Self {
            name: Cow::Borrowed(id.as_str()),
            description: Cow::Borrowed(""),
            id,
            value,
            default: false,
            off_text: Cow::Borrowed("Off"),
            on_text: Cow::Borrowed("On"),
            changed: false,
        }
    }

    /// Sets the display and accessible name (accepts any `&str` or `String`).
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Cow::Owned(name.into());
        self
    }

    /// Sets the display and accessible label without allocating for `&'static str`.
    #[must_use]
    pub fn label(mut self, label: impl Into<Cow<'static, str>>) -> Self {
        self.name = label.into();
        self
    }

    /// Sets an optional description shown in tooltips or status strips.
    #[must_use]
    pub fn description(mut self, description: impl Into<Cow<'static, str>>) -> Self {
        self.description = description.into();
        self
    }

    /// Sets the reset value used by [`Value::default_norm`] and [`Self::reset`].
    #[must_use]
    pub const fn default(mut self, default: bool) -> Self {
        self.default = default;
        self
    }

    /// Sets custom formatted text for the `false` (`off`) and `true` (`on`) states.
    #[must_use]
    pub fn format(
        mut self,
        off: impl Into<Cow<'static, str>>,
        on: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.off_text = off.into();
        self.on_text = on.into();
        self
    }

    /// Returns the current boolean state.
    #[must_use]
    pub const fn get(&self) -> bool {
        *self.value
    }

    /// Whether [`Value::set`] or [`Self::reset`] changed the underlying `bool` during this
    /// adapter's lifetime.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.changed
    }

    /// Resets the underlying `bool` to [`Self::default`].
    pub fn reset(&mut self) {
        if *self.value != self.default {
            *self.value = self.default;
            self.changed = true;
        }
    }
}

impl Value for BoolValue<'_> {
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
    fn description(&self) -> Cow<'static, str> {
        self.description.clone()
    }
    fn norm(&self) -> f64 {
        if *self.value { 1.0 } else { 0.0 }
    }
    fn default_norm(&self) -> f64 {
        if self.default { 1.0 } else { 0.0 }
    }
    fn steps(&self) -> usize {
        1
    }
    fn text(&self) -> String {
        if *self.value {
            self.on_text.as_ref()
        } else {
            self.off_text.as_ref()
        }
        .to_owned()
    }
    fn format_at(&self, norm: f64) -> Option<String> {
        norm.is_finite().then(|| {
            if norm >= 0.5 {
                self.on_text.as_ref()
            } else {
                self.off_text.as_ref()
            }
            .to_owned()
        })
    }
    fn widest_text(&self) -> Option<Cow<'static, str>> {
        if self.on_text.chars().count() >= self.off_text.chars().count() {
            Some(self.on_text.clone())
        } else {
            Some(self.off_text.clone())
        }
    }
    fn parse(&self, text: &str) -> Option<f64> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case(self.on_text.as_ref()) {
            return Some(1.0);
        }
        if trimmed.eq_ignore_ascii_case(self.off_text.as_ref()) {
            return Some(0.0);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" => Some(1.0),
            "off" | "false" | "0" | "no" => Some(0.0),
            _ => None,
        }
    }
    fn begin(&mut self) {}
    fn set(&mut self, norm: f64) {
        if !norm.is_finite() {
            return;
        }
        let next = norm >= 0.5;
        if next != *self.value {
            *self.value = next;
            self.changed = true;
        }
    }
    fn end(&mut self) {}
}

/// Drags `v` over the control's own extent along `axis`, or from the pressed point with `jump`.
/// Returns the value to draw. The wheel stays with the list the control sits in.
pub fn drive(ui: &mut Ui, v: &mut impl Value, axis: Axis, jump: bool) -> f64 {
    let drag = match axis {
        Axis::Y => DragValue::vertical(),
        Axis::X => DragValue::horizontal(),
    };
    let drag = if jump { drag.jump() } else { drag };
    Cx::new(ui).drag(v, &drag.no_wheel())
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

    #[test]
    fn bool_value_defaults_gesture_change_tracking_and_reset() {
        let mut flag = false;
        let mut v = BoolValue::new("ui.bypass", &mut flag)
            .label("Bypass")
            .description("Passes dry audio through")
            .default(true);

        assert_eq!(v.id(), "ui.bypass");
        assert_eq!(v.hit_id(), Id::from("ui.bypass"));
        assert_eq!(Value::name(&v), "Bypass");
        assert_eq!(Value::label(&v), Cow::Borrowed("Bypass"));
        assert_eq!(
            Value::description(&v),
            Cow::Borrowed("Passes dry audio through")
        );
        assert_eq!(v.steps(), 1);
        assert_eq!(v.norm(), 0.0);
        assert_eq!(v.default_norm(), 1.0);
        assert_eq!(v.text(), "Off");
        assert_eq!(v.format_at(0.0).as_deref(), Some("Off"));
        assert_eq!(v.format_at(1.0).as_deref(), Some("On"));
        assert_eq!(v.format_at(f64::NAN), None);
        assert_eq!(v.widest_text(), Some(Cow::Borrowed("Off")));
        assert!(!v.changed());

        // Setting the same value or non-finite values must not mark changed.
        v.begin();
        v.set(0.2);
        v.set(f64::NAN);
        v.set(f64::INFINITY);
        v.end();
        assert!(!v.get());
        assert!(!v.changed());

        // Flipping via gesture updates underlying bool and changed flag.
        commit(&mut v, 1.0);
        assert!(v.get());
        assert!(v.changed());
        assert_eq!(v.norm(), 1.0);
        assert_eq!(v.text(), "On");

        // Resetting restores default (`true`) or changes from `false` -> `true`.
        v.set(0.0);
        assert!(!v.get());
        v.reset();
        assert!(v.get());
        assert!(flag);
    }

    #[test]
    fn bool_value_custom_format_labels_and_parsing() {
        let mut mono = false;
        let mut v = BoolValue::new("out.mono", &mut mono)
            .name("Output Mode")
            .format("Stereo", "Mono");

        assert_eq!(Value::name(&v), "Output Mode");
        assert_eq!(v.text(), "Stereo");
        assert_eq!(v.widest_text(), Some(Cow::Borrowed("Stereo")));
        assert_eq!(v.format_at(0.49).as_deref(), Some("Stereo"));
        assert_eq!(v.format_at(0.50).as_deref(), Some("Mono"));

        assert_eq!(v.parse("mono"), Some(1.0));
        assert_eq!(v.parse(" STEREO "), Some(0.0));
        assert_eq!(v.parse("on"), Some(1.0));
        assert_eq!(v.parse("false"), Some(0.0));
        assert_eq!(v.parse("1"), Some(1.0));
        assert_eq!(v.parse("0"), Some(0.0));
        assert_eq!(v.parse(""), None);
        assert_eq!(v.parse("maybe"), None);

        let parsed = v.parse("Mono").expect("custom label parses");
        commit(&mut v, parsed);
        assert!(v.get());
        assert_eq!(v.text(), "Mono");
        assert!(mono);
    }
}
