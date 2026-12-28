//! One control for one [`Value`]: the face, the size and the extras are chosen, never the gestures.

use std::borrow::Cow;
use std::sync::Arc;

use morf::Ui;
use morf::geometry::Rect;
use morf::prelude::{
    A11y, Align, Button, Color, Cursor, El, Id, Justify, Key, Len, Mods, Pin, TextAlign, block,
    col, row, spacer, stack,
};
use morf::raw::{CanvasKey, Draw as DrawCmd, Focus as _, MemoToken, Path, canvas_keyed};
use morf_kit::behavior::{AltClick, Cx, DragValue, InlineEdit, InlineEditState};
use morf_kit::paint::solid;
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{
    Face, ModReach, ModSpan, PlaneRole, Polarity, RadiusRole, Response, Symbol, Tokens, Tone, Type,
    Value, activated, commit, hover, ink_text, press, symbol,
};

use crate::info_strip::{ParamHintFlags, report_hover_str};
use crate::knob::{KnobArc, KnobStyle, MAX_TICKS, collect_ticks, decimate_ticks, knob_face};
use crate::slider::{FaderStyle, SliderStyle, fader_at, slider_face};

/// Vertical px a number box travels over its range; its own height would be far too touchy.
const BOX_THROW: f32 = 120.0;
/// Part of the range one [`stepper`] button moves a continuous value.
const STEP: f64 = 0.05;

/// What a [`ValueControl`] looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ControlFace {
    /// A dial over its name and readout.
    #[default]
    Knob,
    /// Name and readout over a horizontal rail.
    Slider,
    /// A tall track over its readout and name. It fills the height it is given.
    Fader,
    /// One box: name, readout, and the value as a line along the bottom.
    Pill,
    /// One fat fill-bar (horizontal by default, or vertical via [`ValueControl::vertical`] /
    /// [`vbar_slider`]) showing the centered label at rest and the live mono value while dragging
    /// or inline-editing.
    Bar,
    /// One box between a `-` and a `+` button.
    Stepper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ControlSize {
    Compact,
    #[default]
    Regular,
    Hero,
}

impl ControlSize {
    /// The control's lengths relative to the tokens'.
    const fn scale(self) -> f32 {
        match self {
            Self::Compact => 0.75,
            Self::Regular => 1.0,
            Self::Hero => 1.6,
        }
    }
    const fn text(self) -> Type {
        match self {
            Self::Compact => Type::Micro,
            Self::Regular => Type::Caption,
            Self::Hero => Type::Body,
        }
    }
}

/// Which pointer gesture opens inline exact-value editing on a [`ValueControl`] when
/// [`ValueControl::inline_edit`] is enabled. Keyboard `Enter` on a focused control and clicking
/// the dedicated readout sub-element always work when inline editing is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EditTrigger {
    /// Double-click opens inline edit (Alt-click resets).
    #[default]
    DoubleClick,
    /// Alt-click opens inline edit (double-click resets).
    AltClick,
    /// Secondary (right) click opens inline edit (double-click and Alt-click reset).
    SecondaryClick,
    /// Either Alt-click or secondary (right) click opens inline edit (double-click resets).
    AltSecondaryClick,
    /// Single primary click (without dragging) opens inline edit (Alt-click resets).
    SingleClick,
}

/// How a [`ValueControl`] presents its name and live value readout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReadoutMode {
    /// Face default (captions under knob, header over slider, label-swapping-to-value on bar).
    #[default]
    Default,
    /// Pins a crisp floating [`drag_readout`] pill (`Name · Live Value` plus optional `FINE` /
    /// `SNAP` micro-badges) near the control while dragging.
    FloatingOnDrag,
    /// Horizontal [`ControlFace::Bar`] layout showing label left and mono value right at all times.
    Spread,
}

/// The modulation drawn over a control: a [`ModSpan`] or a [`ModReach`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Modulation {
    Span(ModSpan),
    Reach(ModReach),
}

impl From<ModSpan> for Modulation {
    fn from(span: ModSpan) -> Self {
        Self::Span(span)
    }
}

impl From<ModReach> for Modulation {
    fn from(reach: ModReach) -> Self {
        Self::Reach(reach)
    }
}

type Parse<'a> = Box<dyn Fn(&str) -> Option<f64> + 'a>;

/// How a control looks and behaves, whatever value it shows.
#[derive(Default)]
struct Spec<'a> {
    label: Option<String>,
    description: Option<Cow<'a, str>>,
    hover_hints: Option<ParamHintFlags>,
    no_hover_info: bool,
    auto_reserve: bool,
    face: ControlFace,
    size: ControlSize,
    accent: Option<Tone>,
    knob_style: Option<KnobStyle>,
    knob_arc: KnobArc,
    drag: Option<DragValue<'a>>,
    jump: Option<bool>,
    edit: bool,
    edit_trigger: EditTrigger,
    edit_seed: Option<Cow<'a, str>>,
    parse: Option<Parse<'a>>,
    modulation: Option<Modulation>,
    choices: Option<&'a [&'a str]>,
    bipolar: Option<bool>,
    origin: Option<f32>,
    reserve: Option<Cow<'a, str>>,
    readout_align: Option<TextAlign>,
    ticks: Option<(&'a [f32], bool)>,
    readout_mode: ReadoutMode,
    floating_readout: bool,
    bare: bool,
    disabled: bool,
    wrap: bool,
    vertical: bool,
    spread: bool,
    hover_value: bool,
}

/// Builds a control; see [`value`].
#[must_use]
pub struct ValueControl<'a, V> {
    v: V,
    spec: Spec<'a>,
}

impl<V> std::fmt::Debug for ValueControl<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValueControl")
            .field("face", &self.spec.face)
            .field("size", &self.spec.size)
            .field("edit_trigger", &self.spec.edit_trigger)
            .field("readout_mode", &self.spec.readout_mode)
            .finish_non_exhaustive()
    }
}

/// A control for `v`, which is a bound param or a `&mut` to any [`Value`].
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::{Tokens, Tone, Value};
/// use morf_kit_controls::{ControlFace, ControlSize, value};
/// # fn view(ui: &mut Ui, t: &Tokens, cutoff: &mut impl Value, mix: &mut impl Value) -> [El; 2] {
/// [
///     value(cutoff).size(ControlSize::Hero).accent(Tone::Warning).inline_edit().el(ui, t),
///     value(mix).face(ControlFace::Slider).el(ui, t),
/// ]
/// # }
/// ```
///
/// Every face drags (Shift is fine), wheels, steps with the arrow keys, and resets on a double
/// click or Alt-click. The element dragged has the value's own id.
pub fn value<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    ValueControl {
        v,
        spec: Spec::default(),
    }
}

/// `-`, the value, `+`, in one outline. The middle drags and edits in place; the buttons are
/// `"{id}::dec"` and `"{id}::inc"` and dim at the ends.
pub fn stepper<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    value(v).face(ControlFace::Stepper).inline_edit()
}

/// A compact horizontal fill-bar slider showing the centered label at rest and swapping to the
/// live tabular mono value while dragging or inline-editing. Uses relative drag by default
/// (call [`ValueControl::jump`] with `true` for click-to-jump).
pub fn bar_slider<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    value(v).face(ControlFace::Bar).inline_edit()
}

/// A compact vertical fill-bar slider filling bottom-to-top, showing the centered label at rest
/// and swapping to the live tabular mono value while dragging or inline-editing. Uses relative
/// drag by default (call [`ValueControl::jump`] with `true` for click-to-jump).
pub fn vbar_slider<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    value(v).face(ControlFace::Bar).vertical().inline_edit()
}

/// A crisp floating drag readout pill pinned above `anchor` (`Name · Live Value`, plus optional
/// `FINE` / `SNAP` micro-badges while Shift or Ctrl/Cmd is held). Pass-through so it never steals
/// pointer events.
#[must_use]
pub fn drag_readout(
    t: &Tokens,
    anchor: Id,
    name: &str,
    value_text: &str,
    fine: bool,
    snap: bool,
) -> El {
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

    let mut parts: Vec<El> = Vec::with_capacity(5);
    if !name.is_empty() {
        parts.push(
            ink_text(t, name, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .lines(1)
                .pass_through(),
        );
        parts.push(
            ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim))
                .lines(1)
                .pass_through(),
        );
    }
    parts.push(
        ink_text(t, value_text, Type::Caption, Face::Mono, t.tone(Tone::Ink))
            .lines(1)
            .pass_through(),
    );
    let accent = t.tone(Tone::Accent);
    let badge_bg = accent.with_alpha(0.16);
    let badge = |label: &'static str| {
        row([ink_text(t, label, Type::Micro, Face::Mono, accent)
            .lines(1)
            .pass_through()])
        .center()
        .pad((t.space.xs, t.space.hair))
        .radius(t.radius_for(RadiusRole::Control).min(3.0))
        .fill(badge_bg)
        .pass_through()
    };
    if fine {
        parts.push(badge("FINE"));
    }
    if snap {
        parts.push(badge("SNAP"));
    }

    let pill = row(parts)
        .gap(t.space.xs)
        .align(Align::Center)
        .pad((t.space.s, t.space.xxs.max(2.0)))
        .plane(PlaneRole::Overlay)
        .id(anchor.join("drag_readout"))
        .pass_through()
        .pin(Pin::to(anchor).above().align_center().gap(t.space.xs));
    plane::apply(pill, &surf)
}

impl<'a, V: Value> ValueControl<'a, V> {
    pub fn face(mut self, face: ControlFace) -> Self {
        self.spec.face = face;
        self
    }
    /// Selects the fat centered-label fill-bar face ([`ControlFace::Bar`]).
    pub fn bar(self) -> Self {
        self.face(ControlFace::Bar)
    }
    /// Orients a [`ControlFace::Bar`] vertically (bottom-to-top fill, upward drag increases).
    pub fn vertical(mut self) -> Self {
        self.spec.vertical = true;
        self
    }
    /// A horizontal [`ControlFace::Bar`] with its name at the left and its value at the right,
    /// both always shown. Does not clobber [`Self::floating_readout`] or [`ReadoutMode::FloatingOnDrag`].
    pub fn spread(mut self) -> Self {
        self.spec.spread = true;
        self
    }
    /// Show the value of a centered bar in place of its label on pointer hover.
    pub fn hover_value(mut self) -> Self {
        self.spec.hover_value = true;
        self
    }
    pub fn size(mut self, size: ControlSize) -> Self {
        self.spec.size = size;
        self
    }
    /// The tone of the value itself: the arc, the rail's fill, the grip.
    pub fn accent(mut self, tone: Tone) -> Self {
        self.spec.accent = Some(tone);
        self
    }
    /// Overrides the [`KnobStyle`] used when [`ControlFace::Knob`] renders its face
    /// (defaults to [`KnobStyle::from_tokens`]).
    pub fn knob_style(mut self, style: KnobStyle) -> Self {
        self.spec.knob_style = Some(style);
        self
    }
    /// Selects how [`ControlFace::Knob`] maps its value onto the 270° progress ring
    /// (defaults to [`KnobArc::Standard`]).
    pub fn knob_arc(mut self, arc: KnobArc) -> Self {
        self.spec.knob_arc = arc;
        self
    }
    /// The name shown and spoken, in place of the value's own.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.spec.label = Some(label.into());
        self
    }
    /// Overrides [`Value::description`] when reporting hover/drag status to [`crate::info_strip`].
    pub fn description(mut self, desc: impl Into<Cow<'a, str>>) -> Self {
        self.spec.description = Some(desc.into());
        self
    }
    /// Overrides the interaction hints reported to [`crate::info_strip`] (defaults to
    /// [`ParamHintFlags::STANDARD`]).
    pub fn hover_hints(mut self, hints: ParamHintFlags) -> Self {
        self.spec.hover_hints = Some(hints);
        self
    }
    /// Disables automatic [`crate::report_hover`] updates for this control.
    pub fn no_hover_info(mut self) -> Self {
        self.spec.no_hover_info = true;
        self
    }
    /// Automatically reserves readout width from [`Value::widest_text`] when no explicit
    /// [`Self::reserve`] sample or [`Self::choices`] list is set.
    pub fn auto_reserve(mut self) -> Self {
        self.spec.auto_reserve = true;
        self
    }
    /// Shows neither name nor readout, only the face.
    pub fn bare(mut self) -> Self {
        self.spec.bare = true;
        self
    }
    /// Disables all pointer, wheel, keyboard, and inline-edit interaction (cancelling any open
    /// drag or inline edit immediately) and visually dims the control.
    pub fn disabled(mut self, on: bool) -> Self {
        self.spec.disabled = on;
        self
    }
    /// Drags with `drag` in place of the face's own travel.
    pub fn drag(mut self, drag: DragValue<'a>) -> Self {
        self.spec.drag = Some(drag);
        self
    }
    /// When `true`, pressing on a linear track jumps the value to the pointer position;
    /// when `false`, drags are relative from the current value.
    ///
    /// [`ControlFace::Bar`] defaults to relative drag (`false`) so narrow cells never teleport on
    /// click; [`ControlFace::Slider`] defaults to click-to-jump (`true`).
    pub fn jump(mut self, on: bool) -> Self {
        self.spec.jump = Some(on);
        self
    }
    /// Uses relative drags (no click-to-jump on press). Alias for `.jump(false)`.
    pub fn relative(self) -> Self {
        self.jump(false)
    }
    /// Reserves readout width for `widest` (e.g. `"-88.8 dB"`) so live numeric updates never
    /// jitter layout on [`ControlFace::Bar`] (`.spread()`), [`ControlFace::Knob`],
    /// [`ControlFace::Slider`], [`ControlFace::Fader`], [`ControlFace::Pill`], or
    /// [`ControlFace::Stepper`].
    pub fn reserve(mut self, widest: impl Into<Cow<'a, str>>) -> Self {
        self.spec.reserve = Some(widest.into());
        self
    }
    /// Sets horizontal alignment of the value text inside its reserved readout width
    /// ([`Self::reserve`], [`Self::auto_reserve`], or [`Self::choices`]).
    ///
    /// When unset, trailing readouts ([`ControlFace::Bar`] with `.spread()`, [`ControlFace::Slider`],
    /// labeled [`ControlFace::Pill`]) right-align (`TextAlign::End`) for crisp tabular columns, and
    /// centered readouts ([`ControlFace::Knob`], [`ControlFace::Fader`], [`ControlFace::Stepper`],
    /// bare [`ControlFace::Pill`], centered `Bar`/`VBar`) center (`TextAlign::Center`).
    pub fn readout_align(mut self, align: TextAlign) -> Self {
        self.spec.readout_align = Some(align);
        self
    }
    /// Sets an explicit normalized fill anchor in `0.0..=1.0` (e.g. an asymmetric signed range's
    /// zero point). `.bipolar(true)` maps to `0.5`.
    pub fn origin(mut self, anchor: f32) -> Self {
        if anchor.is_finite() {
            self.spec.origin = Some(anchor.clamp(0.0, 1.0));
        }
        self
    }
    /// Types an exact value: a double click (or [`Self::edit_trigger`]), a click on the readout,
    /// or Enter under the focus ring opens it. It needs a value that can [`Value::parse`], or
    /// [`Self::parse_with`]; on any other value it does nothing, and a double click still resets.
    pub fn inline_edit(mut self) -> Self {
        self.spec.edit = true;
        self
    }
    /// Chooses which pointer gesture opens inline editing when [`Self::inline_edit`] is active.
    pub fn edit_trigger(mut self, trigger: EditTrigger) -> Self {
        self.spec.edit_trigger = trigger;
        self
    }
    /// Initial draft text seeded into the inline editor when opened (e.g. a unitless numeric
    /// string in place of [`Value::text`]).
    pub fn edit_seed(mut self, seed: impl Into<Cow<'a, str>>) -> Self {
        self.spec.edit_seed = Some(seed.into());
        self
    }
    /// [`Self::inline_edit`], reading typed text as a normalized value with `parse`.
    pub fn parse_with(mut self, parse: impl Fn(&str) -> Option<f64> + 'a) -> Self {
        self.spec.parse = Some(Box::new(parse));
        self.inline_edit()
    }
    pub fn modulated(mut self, by: impl Into<Modulation>) -> Self {
        self.spec.modulation = Some(by.into());
        self
    }
    /// Shows `labels[step]` for a stepped value, in place of its text.
    pub fn choices(mut self, labels: &'a [&'a str]) -> Self {
        self.spec.choices = Some(labels);
        self
    }
    /// Draws the control from its centre (`Polarity::Bipolar`) or start (`Polarity::Unipolar`),
    /// overriding [`Value::bipolar`].
    pub fn bipolar(mut self, on: bool) -> Self {
        self.spec.bipolar = Some(on);
        self
    }
    /// Shows subtle detent tick marks at normalized positions `at` (`0.0..=1.0`) on
    /// [`ControlFace::Knob`] (`KnobFace::ticks`) and [`ControlFace::Bar`].
    pub fn detents(mut self, at: &'a [f32]) -> Self {
        self.spec.ticks = Some((at, false));
        self
    }
    /// Shows snap tick marks at normalized positions `at` (`0.0..=1.0`), highlighted while
    /// `active` (for example while a snap modifier is held).
    pub fn snap_ticks(mut self, at: &'a [f32], active: bool) -> Self {
        self.spec.ticks = Some((at, active));
        self
    }
    /// Chooses how the control presents its readout ([`ReadoutMode`]).
    pub fn readout_mode(mut self, mode: ReadoutMode) -> Self {
        self.spec.readout_mode = mode;
        match mode {
            ReadoutMode::Spread => self.spec.spread = true,
            ReadoutMode::FloatingOnDrag => self.spec.floating_readout = true,
            ReadoutMode::Default => {}
        }
        self
    }
    /// When `true`, pins a crisp floating [`drag_readout`] pill (`Name · Live Value` plus
    /// `FINE`/`SNAP` micro-badges) near the control while dragging.
    pub fn floating_readout(mut self, on: bool) -> Self {
        self.spec.floating_readout = on;
        if !on && self.spec.readout_mode == ReadoutMode::FloatingOnDrag {
            self.spec.readout_mode = ReadoutMode::Default;
        }
        self
    }
    /// A stepper's buttons go round from one end to the other.
    pub fn wrap(mut self) -> Self {
        self.spec.wrap = true;
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        self.show(ui, t).el
    }

    /// `changed` is any move this frame, `submitted` a typed value that was taken.
    pub fn show(mut self, ui: &mut Ui, t: &Tokens) -> Response {
        let id = self.v.hit_id();
        let before = clean_norm(self.v.norm());
        let disabled = self.spec.disabled;
        let nudged =
            !disabled && self.spec.face == ControlFace::Stepper && self.spec.nudge(ui, &mut self.v);
        let field = id.join("value");
        let already_editing = Cx::new(ui).state::<InlineEdit>(field).is_editing();
        let drag_open = Cx::new(ui).state::<DragValue<'_>>(id).live().is_some();
        let (edit, submitted) = if disabled {
            if already_editing {
                if ui.focused(field) {
                    ui.blur();
                }
                let mut discard = String::new();
                let _ = Cx::new(ui).run(field, &InlineEdit::new().valid(|_| false), &mut discard);
            }
            // Still pump DragValue with `enabled(false)` so an open drag cancels and restores.
            let _ = Cx::new(ui).value(&mut self.v, &self.spec.travel());
            (None, false)
        } else {
            let run_drag_first = !already_editing
                && (drag_open
                    || (self.spec.edit && self.spec.edit_trigger == EditTrigger::SingleClick));
            if run_drag_first {
                // Always let an open DragValue close its Begin/End bracket (and let SingleClick finish
                // press/release cleanly) before checking whether inline edit should open.
                let drag = Cx::new(ui).value(&mut self.v, &self.spec.travel());
                if drag_open || drag.open || !drag.out.is_empty() {
                    (None, false)
                } else {
                    self.spec.typed(ui, &mut self.v)
                }
            } else {
                let result = self.spec.typed(ui, &mut self.v);
                if result.0.is_none() {
                    let _ = Cx::new(ui).value(&mut self.v, &self.spec.travel());
                }
                result
            }
        };
        let live = if disabled {
            None
        } else {
            Cx::new(ui).state::<DragValue<'_>>(id).live()
        };
        let dragging = !disabled && edit.is_none() && live.is_some();
        let after = clean_norm(self.v.norm());
        let norm = clean_norm(live.filter(|_| edit.is_none()).unwrap_or(after));
        let a11y = ui.accessibility();
        let memo = ui.memo_token();
        let mods = ui.mods();
        let hovered = !disabled && ui.hovered(id);
        let active = !disabled && ui.active(id);
        let is_spread = self.spec.spread || self.spec.readout_mode == ReadoutMode::Spread;
        let show_floating = dragging
            && (self.spec.floating_readout
                || self.spec.readout_mode == ReadoutMode::FloatingOnDrag);

        let hover_f = if disabled { 0.0 } else { hover(ui, t, id) };
        let press_f = if disabled { 0.0 } else { press(ui, t, id) };
        let wants_ticks = matches!(self.spec.face, ControlFace::Knob | ControlFace::Bar);
        let auto_ticks: Option<(Cow<'_, [f32]>, bool)> = if self.spec.ticks.is_some()
            || !wants_ticks
        {
            None
        } else if (dragging || hovered) && mods.command() {
            self.v
                .snap_ticks()
                .filter(|s| !s.is_empty())
                .map(|s| (s, true))
                .or_else(|| {
                    self.v
                        .detents()
                        .filter(|s| !s.is_empty())
                        .map(|s| (s, false))
                })
        } else {
            self.v
                .detents()
                .filter(|s| !s.is_empty())
                .filter(|s| dragging || hovered || hover_f > 0.0 || press_f > 0.0 || s.len() <= 2)
                .map(|s| (s, false))
        };
        let ticks: Option<(&[f32], bool)> = match (self.spec.ticks, auto_ticks.as_ref()) {
            (Some(explicit), _) => Some(explicit),
            (None, Some((cow, active_ticks))) => Some((cow.as_ref(), *active_ticks)),
            (None, None) => None,
        };
        let snap_active = show_floating
            && (ticks.is_some_and(|(_, active_ticks)| active_ticks)
                || (mods.command() && (ticks.is_some() || self.v.snapped(norm, mods).is_some())));

        let needs_name = a11y
            || show_floating
            || self.spec.face == ControlFace::Bar
            || (!self.spec.bare && self.spec.face != ControlFace::Stepper);
        let name = match self.spec.label.take() {
            Some(label) => label,
            None if needs_name => self.v.label().into_owned(),
            None => String::new(),
        };
        let a11y_fallback: Cow<'static, str> = if (a11y || edit.is_some()) && name.is_empty() {
            self.v.label()
        } else {
            Cow::Borrowed("")
        };

        let bar_at_rest_showing_label = self.spec.face == ControlFace::Bar
            && !is_spread
            && !(self.spec.hover_value && hovered)
            && !dragging
            && edit.is_none()
            && !name.is_empty();
        let bare_idle = self.spec.bare
            && edit.is_none()
            && matches!(
                self.spec.face,
                ControlFace::Knob | ControlFace::Slider | ControlFace::Fader
            );
        let needs_text =
            a11y || show_floating || (edit.is_none() && !bar_at_rest_showing_label && !bare_idle);
        let text = if needs_text {
            self.spec.shown(&self.v)
        } else {
            String::new()
        };

        let live_mod_norm: Option<f64> = match self.spec.modulation {
            Some(Modulation::Reach(reach)) => reach.live.and_then(|live_v| {
                if live_v.is_finite() {
                    let clamped = f64::from(live_v.clamp(0.0, 1.0));
                    ((clamped - norm).abs() > 1e-4).then_some(clamped)
                } else {
                    None
                }
            }),
            _ => None,
        };
        let wants_hover_report = !disabled && !self.spec.no_hover_info && (hovered || active);
        let mod_live: Option<String> = if show_floating || wants_hover_report {
            live_mod_norm
                .and_then(|n| self.v.format_at(n))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        if wants_hover_report {
            let hover_name: Cow<'_, str> = if !name.is_empty() {
                Cow::Borrowed(name.as_str())
            } else {
                self.v.label()
            };
            let hover_desc: Cow<'_, str> = match self.spec.description.as_deref() {
                Some(desc) => Cow::Borrowed(desc),
                None => self.v.description(),
            };
            let hints = self.spec.hover_hints.unwrap_or(ParamHintFlags::STANDARD);
            report_hover_str(
                ui,
                id,
                hover_name.as_ref(),
                hover_desc.as_ref(),
                hints,
                |buf| {
                    if !text.is_empty() {
                        buf.push_str(&text);
                    } else {
                        buf.push_str(&self.spec.shown(&self.v));
                    }
                },
                mod_live.as_deref(),
            );
        }

        let auto_reserve_text: Option<Arc<str>> =
            if self.spec.auto_reserve && self.spec.reserve.is_none() && self.spec.choices.is_none()
            {
                let cache = ui.local::<AutoReserveCache>(id.join("auto_reserve"));
                if !cache.populated {
                    cache.text = self
                        .v
                        .widest_text()
                        .filter(|s| !s.is_empty())
                        .map(|s| Arc::<str>::from(s.as_ref()));
                    cache.populated = true;
                }
                cache.text.clone()
            } else {
                None
            };
        let reserve: Option<&str> = self
            .spec
            .reserve
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(auto_reserve_text.as_deref());

        let bipolar = self.spec.bipolar.unwrap_or_else(|| self.v.bipolar());
        let polarity = if bipolar {
            Polarity::Bipolar
        } else {
            Polarity::Unipolar
        };
        let origin = self.spec.origin.unwrap_or(match polarity {
            Polarity::Bipolar => 0.5,
            Polarity::Unipolar => 0.0,
        });

        let draw = Draw {
            t,
            memo,
            id,
            name,
            a11y_fallback,
            text,
            mod_live,
            reserve,
            ticks,
            norm,
            polarity,
            origin,
            hover: hover_f,
            press: press_f,
            focus: !disabled && ui.focus_visible(id),
            dragging,
            a11y,
            mods,
            is_spread,
            show_floating,
            snap_active,
            clickable: !disabled && self.spec.edit && self.spec.choices.is_none(),
            edit,
            spec: &self.spec,
        };
        Response {
            changed: nudged || after != before,
            submitted,
            el: draw.el(ui),
        }
    }
}

#[derive(Default)]
struct AutoReserveCache {
    populated: bool,
    text: Option<Arc<str>>,
}

#[inline]
fn clean_norm(n: f64) -> f64 {
    if n.is_finite() {
        n.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

impl Spec<'_> {
    fn travel(&self) -> DragValue<'_> {
        let default_jump = matches!(self.face, ControlFace::Slider);
        let mut dv = self.drag.unwrap_or(match self.face {
            ControlFace::Knob => DragValue::knob(),
            ControlFace::Slider => DragValue::horizontal(),
            ControlFace::Bar if self.vertical => DragValue::vertical(),
            ControlFace::Bar => DragValue::horizontal(),
            ControlFace::Fader => DragValue::vertical(),
            ControlFace::Pill | ControlFace::Stepper => DragValue::vertical().throw(BOX_THROW),
        });
        let want_jump = match self.drag {
            Some(_) => self.jump == Some(true),
            None => self.jump.unwrap_or(default_jump),
        };
        if want_jump {
            dv = dv.jump();
        }
        if self.edit
            && self.choices.is_none()
            && self.drag.is_none()
            && matches!(
                self.edit_trigger,
                EditTrigger::AltClick | EditTrigger::AltSecondaryClick
            )
        {
            dv = dv.alt_click(AltClick::Type);
        }
        if self.edit
            && self.choices.is_none()
            && self.drag.is_none()
            && self.edit_trigger == EditTrigger::SingleClick
        {
            dv = dv.threshold(morf::DRAG_THRESHOLD);
        }
        if self.disabled {
            dv = dv.enabled(false);
        }
        dv
    }

    fn shown(&self, v: &impl Value) -> String {
        let step = (v.norm() * v.steps() as f64).round() as usize;
        self.choices
            .and_then(|labels| labels.get(step))
            .map_or_else(|| v.text(), |label| (*label).to_owned())
    }

    fn read(&self, v: &impl Value, text: &str) -> Option<f64> {
        let norm = match &self.parse {
            Some(parse) => parse(text),
            None => v.parse(text),
        }?;
        norm.is_finite().then(|| norm.clamp(0.0, 1.0))
    }

    fn trigger_asked(&self, ui: &Ui, id: Id, field: Id) -> bool {
        let enter = ui.focus_visible(id) && ui.keys().iter().any(|k| k.key == Key::Enter);
        if enter || ui.clicked(field) {
            return true;
        }
        match self.edit_trigger {
            EditTrigger::DoubleClick => ui.double_click(id) && !ui.mods().alt,
            EditTrigger::AltClick => ui.mods().alt && ui.edit(id) == Some(morf::Edit::Begin),
            EditTrigger::SecondaryClick => ui.clicked_with(id, Button::Secondary),
            EditTrigger::AltSecondaryClick => {
                ui.clicked_with(id, Button::Secondary)
                    || (ui.mods().alt && ui.edit(id) == Some(morf::Edit::Begin))
            }
            EditTrigger::SingleClick => ui.clicked(id) && !ui.mods().alt,
        }
    }

    /// Runs the text edit. Returns the open draft, and whether a typed value was taken; `v` has
    /// it by then. Never calls `v.text()` or `v.parse()` on idle frames.
    fn typed(&self, ui: &mut Ui, v: &mut impl Value) -> (Option<InlineEditState>, bool) {
        if !self.edit || self.choices.is_some() {
            return (None, false);
        }
        let id = v.hit_id();
        let field = id.join("value");
        let mut cx = Cx::new(ui);
        if !cx.state::<InlineEdit>(field).is_editing() {
            let queued = cx.take_queued_edit(field);
            if queued.is_none() && !self.trigger_asked(cx.ui(), id, field) {
                return (None, false);
            }
            let current = v.text();
            let can_parse = queued
                .as_deref()
                .is_some_and(|s| !s.is_empty() && self.read(v, s).is_some())
                || self.read(v, &current).is_some()
                || self
                    .edit_seed
                    .as_deref()
                    .is_some_and(|s| !s.is_empty() && self.read(v, s).is_some());
            if !can_parse {
                return (None, false);
            }
            let seed = queued
                .as_deref()
                .filter(|s| !s.is_empty())
                .or(self.edit_seed.as_deref())
                .unwrap_or(&current);
            cx.open_edit(field, seed);
            return (Some(cx.state::<InlineEdit>(field).clone()), false);
        }
        let mut text = self
            .edit_seed
            .as_deref()
            .map_or_else(|| v.text(), str::to_owned);
        let action = cx.run(field, &InlineEdit::new(), &mut text);
        if action.open {
            return (Some(cx.state::<InlineEdit>(field).clone()), false);
        }
        let taken = action
            .commits()
            .filter(|(before, after)| before != after)
            .find_map(|(_, after)| self.read(v, after));
        if let Some(norm) = taken {
            commit(v, norm);
        }
        // Typing is over, so the host gets its keys back, unless a click already moved the focus.
        if ui.focused(field) {
            ui.blur();
        }
        (None, taken.is_some())
    }

    /// A press on a stepper button.
    fn nudge(&self, ui: &Ui, v: &mut impl Value) -> bool {
        let id = v.hit_id();
        let step = match v.steps() {
            0 => STEP,
            n => 1.0 / n as f64,
        };
        let by = f64::from(i8::from(activated(ui, id.join("inc"))))
            - f64::from(i8::from(activated(ui, id.join("dec"))));
        let at = v.norm();
        let next = match at + by * step {
            // Rounding must not turn the last step into a lap.
            n if self.wrap && n > 1.0 + step / 2.0 => 0.0,
            n if self.wrap && n < -step / 2.0 => 1.0,
            n => n.clamp(0.0, 1.0),
        };
        if by == 0.0 || next == at {
            return false;
        }
        commit(v, next);
        true
    }
}

/// Compact copyable modulation payload for a bar canvas.
#[derive(Clone, Copy)]
struct BarModPaint {
    lo: f32,
    hi: f32,
    live: Option<(f32, f32)>,
    color: Color,
}

/// Compact copyable detent/snap tick payload for a bar canvas (same cap as [`KnobFace::ticks`]).
#[derive(Clone, Copy)]
struct BarTicks {
    at: [f32; MAX_TICKS],
    len: u8,
    active: bool,
}

impl BarTicks {
    const NONE: Self = Self {
        at: [0.0; MAX_TICKS],
        len: 0,
        active: false,
    };

    fn from_slice(at: &[f32], active: bool) -> Self {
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

/// Everything painted by the single `canvas_keyed` fill layer of [`ControlFace::Bar`].
#[derive(Clone, Copy)]
struct BarPaint {
    vertical: bool,
    norm: f32,
    origin: f32,
    bar_fill: Color,
    origin_tick_color: Color,
    detent_color: Color,
    hairline: f32,
    mod_thick: f32,
    modulation: Option<BarModPaint>,
    ticks: BarTicks,
}

fn rect_path(r: Rect) -> Path {
    let mut p = Path::new();
    p.rect(r);
    p
}

impl BarPaint {
    fn key(&self) -> u64 {
        let mut k = CanvasKey::new(0x6261_7266)
            .bool(self.vertical)
            .f32(self.norm)
            .f32(self.origin)
            .color(self.bar_fill)
            .color(self.origin_tick_color)
            .color(self.detent_color)
            .f32(self.hairline)
            .f32(self.mod_thick);
        k = match self.modulation {
            Some(m) => {
                let k = k.u64(1).f32(m.lo).f32(m.hi).color(m.color);
                match m.live {
                    Some((llo, lhi)) => k.u64(1).f32(llo).f32(lhi),
                    None => k.u64(0),
                }
            }
            None => k.u64(0),
        };
        k = k.u64(u64::from(self.ticks.len)).bool(self.ticks.active);
        for &at in self.ticks.as_slice() {
            k = k.f32(at);
        }
        k.finish()
    }

    fn canvas(self, key: u64) -> El {
        canvas_keyed(key, move |r| {
            let mut out = Vec::with_capacity(4 + usize::from(self.ticks.len));
            if r.w <= 0.0 || r.h <= 0.0 {
                return out;
            }
            let (lo, hi) = (self.norm.min(self.origin), self.norm.max(self.origin));
            if hi - lo > 1e-5 {
                let rect = if self.vertical {
                    let y0 = r.y + (1.0 - hi) * r.h;
                    let h = (hi - lo) * r.h;
                    Rect::new(r.x, y0, r.w, h)
                } else {
                    let x0 = r.x + lo * r.w;
                    let w = (hi - lo) * r.w;
                    Rect::new(x0, r.y, w, r.h)
                };
                out.push(DrawCmd::fill(rect_path(rect), solid(self.bar_fill)));
            }

            // Origin / bipolar center hairline tick when origin sits inside (0, 1).
            let has_origin_line = self.origin > 1e-4 && self.origin < 1.0 - 1e-4;
            if has_origin_line {
                let hair = self.hairline.max(1.0);
                let tick_rect = if self.vertical {
                    let y = r.y + (1.0 - self.origin) * r.h - hair * 0.5;
                    Rect::new(r.x, y, r.w, hair)
                } else {
                    let x = r.x + self.origin * r.w - hair * 0.5;
                    Rect::new(x, r.y, hair, r.h)
                };
                out.push(DrawCmd::fill(
                    rect_path(tick_rect),
                    solid(self.origin_tick_color),
                ));
            }

            // Modulation strip along the bottom (horizontal) or right (vertical) edge.
            if let Some(m) = self.modulation {
                let thick = self.mod_thick;
                let reach_alpha = if m.live.is_some() { 0.45 } else { 1.0 };
                let reach_color = if reach_alpha < 1.0 {
                    m.color.with_alpha(m.color.0.a * reach_alpha)
                } else {
                    m.color
                };
                if m.hi - m.lo > 1e-5 {
                    let rect = if self.vertical {
                        let y0 = r.y + (1.0 - m.hi) * r.h;
                        Rect::new(r.x + r.w - thick, y0, thick, (m.hi - m.lo) * r.h)
                    } else {
                        let x0 = r.x + m.lo * r.w;
                        Rect::new(x0, r.y + r.h - thick, (m.hi - m.lo) * r.w, thick)
                    };
                    out.push(DrawCmd::fill(rect_path(rect), solid(reach_color)));
                }
                if let Some((llo, lhi)) = m.live
                    && lhi - llo > 1e-5
                {
                    let rect = if self.vertical {
                        let y0 = r.y + (1.0 - lhi) * r.h;
                        Rect::new(r.x + r.w - thick, y0, thick, (lhi - llo) * r.h)
                    } else {
                        let x0 = r.x + llo * r.w;
                        Rect::new(x0, r.y + r.h - thick, (lhi - llo) * r.w, thick)
                    };
                    out.push(DrawCmd::fill(rect_path(rect), solid(m.color)));
                }
            }

            // Detent / snap pixel-snapped 1 px notches flush along the bottom (horizontal) or
            // right (vertical) edge, drawn after modulation so the mod strip never covers them.
            if !self.ticks.as_slice().is_empty() {
                let axis_px = if self.vertical { r.h } else { r.w };
                let cross_px = if self.vertical { r.w } else { r.h };
                let len: f32 = if cross_px <= 22.0 { 2.0 } else { 3.0 };
                let min_step = if axis_px > 0.0 { 10.0 / axis_px } else { 1.0 };
                let mut kept = [0.0_f32; MAX_TICKS];
                let kept_len = decimate_ticks(self.ticks.as_slice(), min_step, &mut kept);
                for &at in &kept[..kept_len] {
                    let px_pos = at * axis_px;
                    if px_pos < 6.0 || axis_px - px_pos < 6.0 {
                        continue;
                    }
                    if (at - self.norm).abs() * axis_px < 3.0 {
                        continue;
                    }
                    if has_origin_line && (at - self.origin).abs() * axis_px < 3.0 {
                        continue;
                    }
                    let tick_rect = if self.vertical {
                        let y = (r.y + (1.0 - at) * r.h - 0.5).round();
                        Rect::new(r.x + r.w - len, y, len, 1.0)
                    } else {
                        let x = (r.x + at * r.w - 0.5).round();
                        Rect::new(x, r.y + r.h - len, 1.0, len)
                    };
                    out.push(DrawCmd::fill(
                        rect_path(tick_rect),
                        solid(self.detent_color),
                    ));
                }
            }

            out
        })
        .full()
        .pass_through()
    }
}

/// Everything one frame of a control draws.
struct Draw<'d, 'a> {
    t: &'d Tokens,
    memo: MemoToken,
    id: Id,
    name: String,
    a11y_fallback: Cow<'static, str>,
    text: String,
    mod_live: Option<String>,
    reserve: Option<&'d str>,
    ticks: Option<(&'d [f32], bool)>,
    norm: f64,
    polarity: Polarity,
    origin: f32,
    hover: f32,
    press: f32,
    focus: bool,
    dragging: bool,
    a11y: bool,
    mods: Mods,
    is_spread: bool,
    show_floating: bool,
    snap_active: bool,
    clickable: bool,
    edit: Option<InlineEditState>,
    spec: &'d Spec<'a>,
}

impl Draw<'_, '_> {
    fn el(&self, ui: &mut Ui) -> El {
        let mut el = match self.spec.face {
            ControlFace::Knob => self.knob(ui),
            ControlFace::Slider => self.slider(ui),
            ControlFace::Fader => self.fader(ui),
            ControlFace::Pill => self.pill(ui),
            ControlFace::Bar => self.bar_or_vbar(ui, self.spec.vertical),
            ControlFace::Stepper => self.stepper(ui),
        };
        if self.show_floating {
            let slider_with_header =
                self.spec.face == ControlFace::Slider && (!self.spec.bare || self.edit.is_some());
            let anchor = if slider_with_header {
                self.id.join("outer")
            } else {
                self.id
            };
            let readout_text: Cow<'_, str> = match self.mod_live.as_deref() {
                Some(live) if self.text.is_empty() => Cow::Borrowed(live),
                Some(live) => Cow::Owned(format!("{} → {live}", self.text)),
                None => Cow::Borrowed(self.text.as_str()),
            };
            let pill = drag_readout(
                self.t,
                anchor,
                self.name.as_str(),
                readout_text.as_ref(),
                self.mods.shift,
                self.snap_active,
            );
            el.children.push(pill);
        }
        if self.spec.disabled {
            el = el.disabled().opacity(0.42);
        }
        el
    }

    fn a11y_name(&self) -> &str {
        if self.name.is_empty() {
            self.a11y_fallback.as_ref()
        } else {
            self.name.as_str()
        }
    }

    /// `el` as the thing dragged.
    fn grip(&self, el: El, cursor: Cursor) -> El {
        let el = if self.a11y {
            el.control(A11y::new(self.a11y_name(), "slider").value(self.text.as_str()))
        } else if self.spec.disabled {
            el
        } else {
            el.focusable()
        };
        let el = if self.spec.disabled {
            el.disabled()
        } else {
            el.cursor(cursor)
        };
        el.id(self.id)
    }

    fn height(&self) -> f32 {
        (self.t.size.control * self.spec.size.scale()).max(self.t.size.line)
    }

    fn label(&self) -> El {
        let ink = self.t.tone(Tone::Dim);
        ink_text(
            self.t,
            self.name.as_str(),
            self.spec.size.text(),
            Face::Body,
            ink,
        )
        .lines(1)
    }

    /// The value as text, or the field that is replacing it. `clicks` gives the resting text its
    /// own id, so a click on it opens the field.
    fn readout(&self, ui: &Ui, clicks: bool, default_align: TextAlign) -> El {
        self.readout_styled(
            ui,
            clicks,
            self.spec.size.text(),
            self.t.tone(Tone::Ink),
            default_align,
        )
    }

    fn readout_styled(
        &self,
        ui: &Ui,
        clicks: bool,
        ty: Type,
        ink: Color,
        default_align: TextAlign,
    ) -> El {
        let t = self.t;
        let align = self.spec.readout_align.unwrap_or(default_align);
        let mono = |s: &str| ink_text(t, s, ty, Face::Mono, ink).lines(1);
        let field = self.id.join("value");
        let Some((edit, draft)) = self.edit.as_ref().and_then(|e| Some((e, e.draft()?))) else {
            // As wide as its widest choice or reserved sample, so a step moves nothing.
            let mut el = mono(&self.text).text_align(align);
            if let Some(choices) = self.spec.choices {
                el = el.reserve_all(choices.iter().map(|s| (*s).to_owned()).collect());
            } else if let Some(sample) = self.reserve {
                el = el.reserve(sample);
            }
            return if clicks && self.clickable {
                row([el]).center().cursor(Cursor::Text).id(field)
            } else {
                el
            };
        };
        let body = if edit.selects_all() {
            row([mono(draft)]).fill(t.tone(Tone::Accent).with_alpha(0.35))
        } else {
            let (left, right) = draft.split_at(edit.caret());
            let caret = block(t.stroke.regular, t.text.get(ty)).fill(ink);
            row([mono(left), caret.fixed(), mono(right)])
        };
        let justify = match align {
            TextAlign::Start => Justify::Start,
            TextAlign::Center => Justify::Center,
            TextAlign::End => Justify::End,
        };
        // As wide as what it replaced, so opening it moves nothing.
        let width = ui.rect(field).map_or(0.0, |r| r.w);
        row([body.align(Align::Center)])
            .align(Align::Center)
            .justify(justify)
            .min_w(width)
            .control(A11y::new(self.a11y_name(), "textbox").value(draft))
            .cursor(Cursor::Text)
            .id(field)
    }

    fn knob(&self, ui: &Ui) -> El {
        let t = self.t;
        let mut style = self
            .spec
            .knob_style
            .unwrap_or_else(|| KnobStyle::from_tokens(t));
        style.arc = self.spec.accent.unwrap_or(style.arc);
        let polarity = if let Some(origin) = self.spec.origin {
            if (origin - 0.5).abs() < 1e-4 {
                Polarity::Bipolar
            } else {
                self.polarity
            }
        } else {
            self.polarity
        };
        let mut face = knob_face(t, self.norm as f32)
            .style(style)
            .polarity(polarity)
            .arc(self.spec.knob_arc)
            .hover(self.hover)
            .press(self.press)
            .focus(self.focus)
            .size(t.size.knob * self.spec.size.scale());
        if let Some((ticks, active)) = self.ticks {
            face = face.ticks(ticks, active);
        }
        face = match self.spec.modulation {
            Some(Modulation::Span(span)) => face.mod_span(span),
            Some(Modulation::Reach(reach)) => face.mod_reach(reach),
            None => face,
        };
        let mut parts = vec![face.el()];
        if !self.spec.bare {
            parts.push(self.label());
        }
        if !self.spec.bare || self.edit.is_some() {
            parts.push(self.readout(ui, true, TextAlign::Center));
        }
        let el = col(parts).gap(t.space.xxs).align(Align::Center);
        self.grip(el, Cursor::NsResize)
    }

    fn slider(&self, ui: &Ui) -> El {
        let t = self.t;
        let mut style = SliderStyle::from_tokens(t);
        style.fill = self.spec.accent.unwrap_or(style.fill);
        let mut face = slider_face(t, self.norm as f32)
            .style(style)
            .polarity(self.polarity)
            .hover(self.hover)
            .focus(self.focus)
            .thickness((t.size.line * self.spec.size.scale()).max(t.size.dot * 2.0));
        if let Some(origin) = self.spec.origin {
            face = face.origin(origin);
        }
        face = match self.spec.modulation {
            Some(Modulation::Span(span)) => face.mod_span(span),
            Some(Modulation::Reach(reach)) => face.mod_reach(reach),
            None => face,
        };
        let rail = self.grip(face.el(), Cursor::EwResize);
        if self.spec.bare && self.edit.is_none() {
            return rail;
        }
        let mut head = Vec::with_capacity(3);
        if !self.spec.bare {
            head.push(self.label());
        }
        head.extend([spacer(), self.readout(ui, true, TextAlign::End)]);
        let head = row(head).gap(t.rhythm().pair).align(Align::Center);
        let el = col([head, rail])
            .gap(t.space.xs)
            .align(Align::Stretch)
            .min_w(0.0);
        if self.show_floating {
            el.id(self.id.join("outer"))
        } else {
            el
        }
    }

    fn fader(&self, ui: &Ui) -> El {
        let t = self.t;
        let track = plane::apply(
            block(Len::Pct(100.0), Len::Pct(100.0)),
            &plane::surface(
                t,
                Role::Inset,
                Role::Group,
                Emphasis::Tonal,
                State::NONE,
                0.0,
                0.0,
            ),
        );
        let style = FaderStyle {
            thumb: self.spec.accent.unwrap_or(FaderStyle::default().thumb),
            ..FaderStyle::default()
        };
        let fader = fader_at(ui, t, self.id, self.norm, track)
            .style(style)
            .w(self.height())
            .el();
        let fader = self
            .grip(fader, Cursor::NsResize)
            .h(Len::Fill)
            .grow(1.0)
            .min_h(t.size.knob * self.spec.size.scale());
        let mut parts = vec![fader];
        if !self.spec.bare || self.edit.is_some() {
            parts.push(self.readout(ui, true, TextAlign::Center));
        }
        if !self.spec.bare {
            parts.push(self.label());
        }
        col(parts)
            .gap(t.space.xxs)
            .align(Align::Center)
            .h(Len::Fill)
    }

    fn field(&self) -> plane::Surface {
        let state = State::interactive(self.hover > 0.0, false, self.focus, false);
        plane::field(self.t, state, self.hover)
    }

    /// The value as a line, from the origin (`0.0`, `0.5`, or custom `.origin()`).
    fn line(&self) -> El {
        let from = self.origin;
        let norm = self.norm as f32;
        let (lo, hi) = (norm.min(from), norm.max(from));
        let tone = self.spec.accent.unwrap_or(Tone::Accent);
        let part = |share: f32| block(0.0, self.t.stroke.regular).basis(0.0).grow(share);
        row([
            part(lo),
            part(hi - lo).fill(self.t.tone(tone)),
            part(1.0 - hi),
        ])
        .align(Align::Stretch)
    }

    fn bar_height(&self) -> f32 {
        match self.spec.size {
            ControlSize::Compact => (self.t.size.control - 4.0).max(self.t.size.line),
            ControlSize::Regular => self.t.size.control,
            ControlSize::Hero => self.t.size.control + 4.0,
        }
    }

    fn vbar_width(&self) -> f32 {
        match self.spec.size {
            ControlSize::Compact => self.t.size.control + 8.0,
            ControlSize::Regular => self.t.size.control + 14.0,
            ControlSize::Hero => self.t.size.control + 20.0,
        }
    }

    fn bar_surface(&self) -> (plane::Surface, Color, Color) {
        let t = self.t;
        let state = State::interactive(self.hover > 0.0, self.press > 0.0, self.focus, false);
        let mut surf = plane::surface(
            t,
            Role::Inset,
            Role::Group,
            Emphasis::Tonal,
            state,
            self.hover,
            self.press,
        );
        let well = t.tone(Tone::Well);
        let accent = t.tone(self.spec.accent.unwrap_or(Tone::Accent));
        let dark_well = well.0.l < 0.5;
        // A neutral fill is a step over the highest plane, so it shows on any, and does not shout
        // like one lifted to the lightness of an accent.
        let neutral = accent.0.c < 0.02;
        let bar_l = if neutral {
            let top = t.tone(Tone::Overlay).0.l;
            let step = 0.035 + 0.03 * self.hover;
            if dark_well { top + step } else { top - step }
        } else if dark_well {
            accent.0.l.clamp(0.42, 0.50 + 0.03 * self.hover)
        } else {
            accent.0.l.clamp(0.68 - 0.03 * self.hover, 0.78)
        };
        let bar_fill = Color::oklch(bar_l, accent.0.c, accent.0.h);
        surf.fill = Some(well.mix(t.tone(Tone::Ink), self.hover * 0.04));
        surf.radius = t.radius_for(RadiusRole::Control).min(2.0);
        let ink = plane::readable(t.tone(Tone::Ink), &[well, bar_fill], plane::AA_TEXT);
        (surf, bar_fill, ink)
    }

    fn bar_modulation(&self, norm: f32) -> Option<BarModPaint> {
        let t = self.t;
        let modulation = self.spec.modulation?;
        match modulation {
            Modulation::Span(span) => {
                let target = (norm + span.delta).clamp(0.0, 1.0);
                let (lo, hi) = (norm.min(target), norm.max(target));
                let color = t.tone(span.tone.unwrap_or(t.chrome.mod_tone));
                (hi > lo).then_some(BarModPaint {
                    lo,
                    hi,
                    live: None,
                    color,
                })
            }
            Modulation::Reach(reach) => {
                let color = reach
                    .color
                    .unwrap_or_else(|| t.tone(reach.tone.unwrap_or(t.chrome.mod_tone)));
                let lo = reach.lo.clamp(0.0, 1.0);
                let hi = reach.hi.clamp(0.0, 1.0);
                let live = reach.live_span(norm).map(|(span, _)| span);
                (hi > lo || live.is_some()).then_some(BarModPaint {
                    lo,
                    hi,
                    live,
                    color,
                })
            }
        }
    }

    fn bar_center_text(&self, ui: &Ui, ink: Color) -> El {
        let t = self.t;
        if self.edit.is_some() {
            self.readout_styled(ui, false, Type::Label, ink, TextAlign::Center)
        } else if self.dragging
            || (self.spec.hover_value && ui.hovered(self.id))
            || self.name.is_empty()
        {
            let align = self.spec.readout_align.unwrap_or(TextAlign::Center);
            let mut el = ink_text(t, self.text.as_str(), Type::Label, Face::Mono, ink)
                .lines(1)
                .text_align(align);
            if let Some(choices) = self.spec.choices {
                el = el.reserve_all(choices.iter().map(|s| (*s).to_owned()).collect());
            } else if let Some(sample) = self.reserve {
                el = el.reserve(sample);
            }
            el
        } else {
            ink_text(t, self.name.as_str(), Type::Label, Face::Body, ink).lines(1)
        }
    }

    fn bar_paint(&self, vertical: bool, bar_fill: Color, ink: Color) -> (BarPaint, u64) {
        let t = self.t;
        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let raw_ticks = self.ticks.map_or(BarTicks::NONE, |(at, active)| {
            BarTicks::from_slice(at, active)
        });
        let reveal = self.hover.max(self.press).clamp(0.0, 1.0);
        let resting_suppressed = !raw_ticks.active && reveal == 0.0 && raw_ticks.len > 2;
        let ticks = if resting_suppressed {
            BarTicks::NONE
        } else {
            raw_ticks
        };
        let detent_alpha = if ticks.active {
            0.40
        } else if ticks.len > 2 {
            0.20 * reveal
        } else {
            0.20
        };
        let detent_color = ink.with_alpha(detent_alpha);
        let paint = BarPaint {
            vertical,
            norm,
            origin: self.origin,
            bar_fill,
            origin_tick_color: t.tone(Tone::Dim).with_alpha(0.45),
            detent_color,
            hairline: t.stroke.hairline,
            mod_thick: t.stroke.bold.max(2.0),
            modulation: self.bar_modulation(norm),
            ticks,
        };
        let key = paint.key();
        (paint, key)
    }

    fn bar_or_vbar(&self, ui: &Ui, vertical: bool) -> El {
        let t = self.t;
        let (surf, bar_fill, ink) = self.bar_surface();
        let (paint, canvas_key) = self.bar_paint(vertical, bar_fill, ink);
        let cursor = if vertical {
            Cursor::NsResize
        } else {
            Cursor::EwResize
        };
        let bar_h = self.bar_height();
        let vbar_w = self.vbar_width();
        let spread = !vertical && self.is_spread;

        let build = || {
            let fill_layer = paint.canvas(canvas_key);
            let text_layer = if spread {
                let name = ink_text(t, self.name.as_str(), Type::Label, Face::Body, ink).lines(1);
                let value = self.readout_styled(ui, false, Type::Label, ink, TextAlign::End);
                row([name.min_w(0.0), spacer(), value.shrink(0.0)])
                    .gap(t.rhythm().pair)
                    .align(Align::Center)
                    .pad((t.space.s, 0.0))
                    .full()
                    .pass_through()
            } else {
                let pad = if vertical {
                    (t.space.xs, t.space.xs)
                } else {
                    (t.space.s, 0.0)
                };
                row([self.bar_center_text(ui, ink)])
                    .center()
                    .pad(pad)
                    .full()
                    .pass_through()
            };
            let body = if vertical {
                stack([fill_layer, text_layer])
                    .w(vbar_w)
                    .min_h(bar_h * 2.0)
                    .clip()
            } else {
                stack([fill_layer, text_layer]).h(bar_h).clip()
            };
            self.grip(plane::apply(body, &surf), cursor)
        };

        // Memoize the entire bar subtree when not in inline edit, a11y is off, and no floating
        // pill is attached, eliminating per-frame element and flex-tree rebuilds.
        if !self.a11y && self.edit.is_none() && !self.show_floating {
            let slot = CanvasKey::new(0x4d42_6172).of(&self.id).finish();
            let mut mk = plane::key(CanvasKey::new(0x4d42_6172), &surf)
                .u64(slot)
                .u64(canvas_key)
                .bool(vertical)
                .bool(spread)
                .bool(self.dragging)
                .bool(self.spec.disabled)
                .f32(bar_h)
                .color(ink)
                .f32(t.text.label)
                .font(t.fonts.get(Face::Body))
                .font(t.fonts.get(Face::Mono));
            if vertical {
                mk = mk.f32(vbar_w).f32(t.space.xs);
            } else {
                mk = mk.f32(t.space.s).f32(t.rhythm().pair);
            }
            if spread {
                mk = mk.str(&self.name).str(&self.text);
            } else if self.dragging
                || (self.spec.hover_value && ui.hovered(self.id))
                || self.name.is_empty()
            {
                mk = mk.u64(1).str(&self.text);
            } else {
                mk = mk.u64(0).str(&self.name);
            }
            if let Some(choices) = self.spec.choices {
                mk = mk.u64(1 + choices.len() as u64);
                for c in choices {
                    mk = mk.str(c);
                }
            } else if let Some(sample) = self.reserve {
                mk = mk.u64(u64::MAX).str(sample);
            } else {
                mk = mk.u64(0);
            }
            let align_key: u64 = match self.spec.readout_align {
                None => 0,
                Some(TextAlign::Start) => 1,
                Some(TextAlign::Center) => 2,
                Some(TextAlign::End) => 3,
            };
            mk = mk.u64(align_key);
            return self.memo.memo(slot, mk.finish(), build);
        }

        build()
    }

    fn pill(&self, ui: &Ui) -> El {
        let t = self.t;
        let mut parts = Vec::with_capacity(3);
        if !self.spec.bare {
            parts.extend([self.label(), spacer()]);
        }
        let default_align = if self.spec.bare {
            TextAlign::Center
        } else {
            TextAlign::End
        };
        parts.push(self.readout(ui, false, default_align));
        let content = row(parts)
            .gap(t.rhythm().pair)
            .align(Align::Center)
            .justify(Justify::Center)
            .pad((t.space.s, 0.0))
            .grow(1.0);
        let el = col([content, self.line()])
            .align(Align::Stretch)
            .h(self.height())
            .clip();
        self.grip(plane::apply(el, &self.field()), Cursor::NsResize)
    }

    fn stepper(&self, ui: &mut Ui) -> El {
        let t = self.t;
        let mut parts = Vec::with_capacity(2);
        if !self.spec.bare && !self.name.is_empty() && self.spec.label.is_some() {
            parts.push(self.label());
        }
        parts.push(self.readout(ui, false, TextAlign::Center));
        let middle = row(parts)
            .gap(t.rhythm().pair)
            .center()
            .pad((t.space.xs, 0.0))
            .grow(1.0);
        let middle = self.grip(middle, Cursor::NsResize);
        let ends = !self.spec.wrap;
        let dec = self.button(
            ui,
            "dec",
            Symbol::Minus,
            self.spec.disabled || (ends && self.norm <= 0.0),
        );
        let inc = self.button(
            ui,
            "inc",
            Symbol::Plus,
            self.spec.disabled || (ends && self.norm >= 1.0),
        );
        let el = row([dec, middle, inc])
            .align(Align::Stretch)
            .h(self.height())
            .clip();
        plane::apply(el, &self.field())
    }

    fn button(&self, ui: &mut Ui, part: &'static str, mark: Symbol, spent: bool) -> El {
        let t = self.t;
        let id = self.id.join(part);
        let (h, p) = if self.spec.disabled {
            (0.0, 0.0)
        } else {
            (hover(ui, t, id), press(ui, t, id))
        };
        let state = State::interactive(
            h > 0.0,
            p > 0.0,
            !self.spec.disabled && ui.focus_visible(id),
            self.spec.disabled,
        );
        let surf = plane::surface(t, Role::Control, Role::Field, Emphasis::Quiet, state, h, p);
        let ink = t.tone(Tone::Dim).mix(surf.ink, h);
        let ink = if spent { ink.with_alpha(0.35) } else { ink };
        let el = plane::apply(
            row([symbol(t, mark, ink)]).center().pad((t.space.xs, 0.0)),
            &surf,
        );
        let el = if self.a11y {
            let verb = match mark {
                Symbol::Minus => "Decrease",
                _ => "Increase",
            };
            el.control(A11y::new(format!("{verb} {}", self.a11y_name()), "button"))
        } else if self.spec.disabled {
            el
        } else {
            el.focusable()
        };
        let el = if self.spec.disabled {
            el.disabled()
        } else {
            el
        };
        el.id(id)
    }
}
