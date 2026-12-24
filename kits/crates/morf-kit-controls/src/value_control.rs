//! One control for one [`Value`]: the face, the size and the extras are chosen, never the gestures.

use morf::Ui;
use morf::prelude::{
    A11y, Align, Cursor, El, Id, Justify, Key, Len, block, col, row, spacer, stack,
};
use morf_kit::behavior::{Cx, DragValue, InlineEdit, InlineEditState};
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{
    Face, ModReach, ModSpan, Polarity, RadiusRole, Response, Symbol, Tokens, Tone, Type, Value,
    activated, commit, hover, ink_text, press, symbol,
};

use crate::knob::{KnobStyle, knob_face};
use crate::slider::{FaderStyle, SliderStyle, fader_at, slider_face};

/// Diagonal px a knob travels over its range.
const KNOB_THROW: f32 = 160.0;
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
    face: ControlFace,
    size: ControlSize,
    accent: Option<Tone>,
    drag: Option<DragValue>,
    edit: bool,
    parse: Option<Parse<'a>>,
    modulation: Option<Modulation>,
    choices: Option<&'a [&'a str]>,
    bipolar: Option<bool>,
    bare: bool,
    wrap: bool,
    vertical: bool,
    spread: bool,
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
/// live tabular mono value while dragging or inline-editing.
pub fn bar_slider<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    value(v).face(ControlFace::Bar).inline_edit()
}

/// A compact vertical fill-bar slider filling bottom-to-top, showing the centered label at rest
/// and swapping to the live tabular mono value while dragging or inline-editing.
pub fn vbar_slider<'a, V: Value>(v: V) -> ValueControl<'a, V> {
    value(v).face(ControlFace::Bar).vertical().inline_edit()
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
    /// both always shown.
    pub fn spread(mut self) -> Self {
        self.spec.spread = true;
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
    /// The name shown and spoken, in place of the value's own.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.spec.label = Some(label.into());
        self
    }
    /// Shows neither name nor readout, only the face.
    pub fn bare(mut self) -> Self {
        self.spec.bare = true;
        self
    }
    /// Drags with `drag` in place of the face's own travel.
    pub fn drag(mut self, drag: DragValue) -> Self {
        self.spec.drag = Some(drag);
        self
    }
    /// Types an exact value: a double click, a click on the readout, or Enter under the focus ring
    /// opens it. It needs a value that can [`Value::parse`], or [`Self::parse_with`]; on any other
    /// value it does nothing, and a double click still resets. While it is on, Alt-click resets.
    pub fn inline_edit(mut self) -> Self {
        self.spec.edit = true;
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
        let before = self.v.norm();
        let nudged = self.spec.face == ControlFace::Stepper && self.spec.nudge(ui, &mut self.v);
        let (edit, submitted) = self.spec.typed(ui, &mut self.v);
        if edit.is_none() {
            let _ = Cx::new(ui).value(&mut self.v, &self.spec.travel());
        }
        let live = Cx::new(ui).state::<DragValue>(id).live();
        let dragging = edit.is_none() && live.is_some();
        let norm = live
            .filter(|_| edit.is_none())
            .unwrap_or_else(|| self.v.norm());
        let draw = Draw {
            t,
            id,
            name: match self.spec.label.take() {
                Some(label) => label,
                None => self.v.label().into_owned(),
            },
            text: self.spec.shown(&self.v),
            norm: norm.clamp(0.0, 1.0),
            polarity: if self.spec.bipolar.unwrap_or_else(|| self.v.bipolar()) {
                Polarity::Bipolar
            } else {
                Polarity::Unipolar
            },
            hover: hover(ui, t, id),
            press: press(ui, t, id),
            focus: ui.focus_visible(id),
            dragging,
            clickable: self.spec.editable(&self.v),
            edit,
            spec: &self.spec,
        };
        Response {
            changed: nudged || self.v.norm() != before,
            submitted,
            el: draw.el(ui),
        }
    }
}

impl Spec<'_> {
    fn travel(&self) -> DragValue {
        self.drag.unwrap_or(match self.face {
            ControlFace::Knob => DragValue::knob(KNOB_THROW),
            ControlFace::Slider => DragValue::horizontal().jump(),
            ControlFace::Bar if self.vertical => DragValue::vertical().jump(),
            ControlFace::Bar => DragValue::horizontal().jump(),
            ControlFace::Fader => DragValue::vertical(),
            ControlFace::Pill | ControlFace::Stepper => DragValue::vertical().throw(BOX_THROW),
        })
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

    /// Whether typing can set `v`: it must at least read its own text back.
    fn editable(&self, v: &impl Value) -> bool {
        self.edit && self.choices.is_none() && self.read(v, &v.text()).is_some()
    }

    /// Runs the text edit. Returns the open draft, and whether a typed value was taken; `v` has
    /// it by then.
    fn typed(&self, ui: &mut Ui, v: &mut impl Value) -> (Option<InlineEditState>, bool) {
        let id = v.hit_id();
        let field = id.join("value");
        let mut cx = Cx::new(ui);
        if !cx.state::<InlineEdit>(field).is_editing() {
            let ui = cx.ui();
            let enter = ui.focus_visible(id) && ui.keys().iter().any(|k| k.key == Key::Enter);
            let asked = enter || ui.clicked(field) || ui.double_click(id) && !ui.mods().alt;
            if !asked || !self.editable(v) {
                return (None, false);
            }
            cx.open_edit(field, &v.text());
            return (Some(cx.state::<InlineEdit>(field).clone()), false);
        }
        let mut text = v.text();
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

/// Everything one frame of a control draws.
struct Draw<'d, 'a> {
    t: &'d Tokens,
    id: Id,
    name: String,
    text: String,
    norm: f64,
    polarity: Polarity,
    hover: f32,
    press: f32,
    focus: bool,
    dragging: bool,
    clickable: bool,
    edit: Option<InlineEditState>,
    spec: &'d Spec<'a>,
}

impl Draw<'_, '_> {
    fn el(&self, ui: &mut Ui) -> El {
        match self.spec.face {
            ControlFace::Knob => self.knob(ui),
            ControlFace::Slider => self.slider(ui),
            ControlFace::Fader => self.fader(ui),
            ControlFace::Pill => self.pill(ui),
            ControlFace::Bar if self.spec.vertical => self.vbar(ui),
            ControlFace::Bar => self.bar(ui),
            ControlFace::Stepper => self.stepper(ui),
        }
    }

    /// `el` as the thing dragged.
    fn grip(&self, el: El, cursor: Cursor) -> El {
        el.a11y(A11y::new(self.name.as_str(), "slider").value(self.text.as_str()))
            .cursor(cursor)
            .focusable()
            .id(self.id)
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
    fn readout(&self, ui: &Ui, clicks: bool) -> El {
        self.readout_styled(ui, clicks, self.spec.size.text(), self.t.tone(Tone::Ink))
    }

    fn readout_styled(&self, ui: &Ui, clicks: bool, ty: Type, ink: morf::prelude::Color) -> El {
        let t = self.t;
        let mono = |s: &str| ink_text(t, s, ty, Face::Mono, ink).lines(1);
        let field = self.id.join("value");
        let Some((edit, draft)) = self.edit.as_ref().and_then(|e| Some((e, e.draft()?))) else {
            // As wide as its widest choice, so a step moves nothing.
            let mut el = mono(&self.text);
            if let Some(choices) = self.spec.choices {
                el = el.reserve_all(choices.iter().map(|s| (*s).to_owned()).collect());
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
        // As wide as what it replaced, so opening it moves nothing.
        let width = ui.rect(field).map_or(0.0, |r| r.w);
        row([body.align(Align::Center)])
            .center()
            .min_w(width)
            .a11y(A11y::new(self.name.as_str(), "textbox").value(draft))
            .cursor(Cursor::Text)
            .focusable()
            .id(field)
    }

    fn knob(&self, ui: &Ui) -> El {
        let t = self.t;
        let mut style = KnobStyle::from_tokens(t);
        style.arc = self.spec.accent.unwrap_or(style.arc);
        let mut face = knob_face(t, self.norm as f32)
            .style(style)
            .polarity(self.polarity)
            .hover(self.hover)
            .press(self.press)
            .focus(self.focus)
            .size(t.size.knob * self.spec.size.scale());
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
            parts.push(self.readout(ui, true));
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
        head.extend([spacer(), self.readout(ui, true)]);
        let head = row(head).gap(t.rhythm().pair).align(Align::Center);
        col([head, rail])
            .gap(t.space.xs)
            .align(Align::Stretch)
            .min_w(0.0)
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
            parts.push(self.readout(ui, true));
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
        plane::surface(
            self.t,
            Role::Field,
            Role::Canvas,
            Emphasis::Tonal,
            state,
            self.hover,
            0.0,
        )
    }

    /// The value as a line, from the left or from the middle.
    fn line(&self) -> El {
        let from = match self.polarity {
            Polarity::Bipolar => 0.5,
            Polarity::Unipolar => 0.0,
        };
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

    fn bar_surface(&self) -> (plane::Surface, morf::Color, morf::Color) {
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
        let bar_fill = morf::Color::oklch(bar_l, accent.0.c, accent.0.h);
        surf.fill = Some(well.mix(t.tone(Tone::Ink), self.hover * 0.04));
        surf.radius = t.radius_for(RadiusRole::Control).min(2.0);
        let ink = plane::readable(t.tone(Tone::Ink), &[well, bar_fill], plane::AA_TEXT);
        (surf, bar_fill, ink)
    }

    fn bar_modulation(&self, norm: f32) -> Option<(f32, f32, morf::Color)> {
        let t = self.t;
        let modulation = self.spec.modulation?;
        let (lo, hi, mod_color) = match modulation {
            Modulation::Span(span) => {
                let target = (norm + span.delta).clamp(0.0, 1.0);
                let c = t.tone(span.tone.unwrap_or(t.chrome.mod_tone));
                (norm.min(target), norm.max(target), c)
            }
            Modulation::Reach(reach) => {
                let c = reach
                    .color
                    .unwrap_or_else(|| t.tone(reach.tone.unwrap_or(t.chrome.mod_tone)));
                (reach.lo.clamp(0.0, 1.0), reach.hi.clamp(0.0, 1.0), c)
            }
        };
        (hi > lo).then_some((lo, hi, mod_color))
    }

    fn bar_center_text(&self, ui: &Ui, ink: morf::Color) -> El {
        let t = self.t;
        if self.edit.is_some() {
            self.readout_styled(ui, false, Type::Label, ink)
        } else if self.dragging || self.name.is_empty() {
            ink_text(t, self.text.as_str(), Type::Label, Face::Mono, ink).lines(1)
        } else {
            ink_text(t, self.name.as_str(), Type::Label, Face::Body, ink).lines(1)
        }
    }

    fn bar(&self, ui: &Ui) -> El {
        let t = self.t;
        let (surf, bar_fill, ink) = self.bar_surface();

        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let share = |frac: f32| {
            block(0.0, Len::Fill)
                .basis(0.0)
                .grow(frac.max(0.0))
                .radius(0.0)
        };
        let fill_layer = match self.polarity {
            Polarity::Unipolar => {
                let mut parts = Vec::with_capacity(2);
                if norm > 0.0 {
                    parts.push(share(norm).fill(bar_fill));
                }
                if norm < 1.0 {
                    parts.push(share(1.0 - norm));
                }
                row(parts).align(Align::Stretch).full().pass_through()
            }
            Polarity::Bipolar => {
                let tick = block(t.stroke.hairline, Len::Fill)
                    .fill(t.tone(Tone::Dim).with_alpha(0.45))
                    .radius(0.0)
                    .fixed();
                let parts = if norm > 0.5 {
                    vec![
                        share(0.5),
                        tick,
                        share(norm - 0.5).fill(bar_fill),
                        share(1.0 - norm),
                    ]
                } else if norm < 0.5 {
                    vec![
                        share(norm),
                        share(0.5 - norm).fill(bar_fill),
                        tick,
                        share(0.5),
                    ]
                } else {
                    vec![share(0.5), tick, share(0.5)]
                };
                row(parts).align(Align::Stretch).full().pass_through()
            }
        };

        let mut layers = vec![fill_layer];
        if let Some((lo, hi, mod_color)) = self.bar_modulation(norm) {
            let mod_h = t.stroke.bold.max(2.0);
            let mod_bar = row([
                block(0.0, mod_h).basis(0.0).grow(lo).radius(0.0),
                block(0.0, mod_h)
                    .basis(0.0)
                    .grow(hi - lo)
                    .fill(mod_color)
                    .radius(0.0),
                block(0.0, mod_h).basis(0.0).grow(1.0 - hi).radius(0.0),
            ])
            .align(Align::Stretch)
            .w(Len::Fill)
            .pass_through();
            layers.push(col([spacer(), mod_bar]).full().pass_through());
        }

        let text = if self.spec.spread {
            let name = ink_text(t, self.name.as_str(), Type::Label, Face::Body, ink).lines(1);
            let value = self.readout_styled(ui, false, Type::Label, ink);
            row([name.min_w(0.0), spacer(), value.shrink(0.0)])
                .gap(t.rhythm().pair)
                .align(Align::Center)
        } else {
            row([self.bar_center_text(ui, ink)]).center()
        };
        layers.push(text.pad((t.space.s, 0.0)).full().pass_through());

        let body = stack(layers).h(self.bar_height()).clip();
        self.grip(plane::apply(body, &surf), Cursor::EwResize)
    }

    fn vbar(&self, ui: &Ui) -> El {
        let t = self.t;
        let (surf, bar_fill, ink) = self.bar_surface();

        let norm = (self.norm as f32).clamp(0.0, 1.0);
        let share = |frac: f32| {
            block(Len::Fill, 0.0)
                .basis(0.0)
                .grow(frac.max(0.0))
                .radius(0.0)
        };
        let fill_layer = match self.polarity {
            Polarity::Unipolar => {
                let mut parts = Vec::with_capacity(2);
                if norm < 1.0 {
                    parts.push(share(1.0 - norm));
                }
                if norm > 0.0 {
                    parts.push(share(norm).fill(bar_fill));
                }
                col(parts).align(Align::Stretch).full().pass_through()
            }
            Polarity::Bipolar => {
                let tick = block(Len::Fill, t.stroke.hairline)
                    .fill(t.tone(Tone::Dim).with_alpha(0.45))
                    .radius(0.0)
                    .fixed();
                let parts = if norm > 0.5 {
                    vec![
                        share(1.0 - norm),
                        share(norm - 0.5).fill(bar_fill),
                        tick,
                        share(0.5),
                    ]
                } else if norm < 0.5 {
                    vec![
                        share(0.5),
                        tick,
                        share(0.5 - norm).fill(bar_fill),
                        share(norm),
                    ]
                } else {
                    vec![share(0.5), tick, share(0.5)]
                };
                col(parts).align(Align::Stretch).full().pass_through()
            }
        };

        let mut layers = vec![fill_layer];
        if let Some((lo, hi, mod_color)) = self.bar_modulation(norm) {
            let mod_w = t.stroke.bold.max(2.0);
            let mod_bar = col([
                block(mod_w, 0.0).basis(0.0).grow(1.0 - hi).radius(0.0),
                block(mod_w, 0.0)
                    .basis(0.0)
                    .grow(hi - lo)
                    .fill(mod_color)
                    .radius(0.0),
                block(mod_w, 0.0).basis(0.0).grow(lo).radius(0.0),
            ])
            .align(Align::Stretch)
            .h(Len::Fill)
            .pass_through();
            layers.push(row([spacer(), mod_bar]).full().pass_through());
        }

        let text_layer = row([self.bar_center_text(ui, ink)])
            .center()
            .pad((t.space.xs, t.space.xs))
            .full()
            .pass_through();
        layers.push(text_layer);

        let body = stack(layers)
            .w(self.vbar_width())
            .min_h(self.bar_height() * 2.0)
            .clip();
        self.grip(plane::apply(body, &surf), Cursor::NsResize)
    }

    fn pill(&self, ui: &Ui) -> El {
        let t = self.t;
        let mut parts = Vec::with_capacity(3);
        if !self.spec.bare {
            parts.extend([self.label(), spacer()]);
        }
        parts.push(self.readout(ui, false));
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
        if !self.spec.bare && self.spec.label.is_some() {
            parts.push(self.label());
        }
        parts.push(self.readout(ui, false));
        let middle = row(parts)
            .gap(t.rhythm().pair)
            .center()
            .pad((t.space.xs, 0.0))
            .grow(1.0);
        let middle = self.grip(middle, Cursor::NsResize);
        let ends = !self.spec.wrap;
        let dec = self.button(ui, "dec", Symbol::Minus, ends && self.norm <= 0.0);
        let inc = self.button(ui, "inc", Symbol::Plus, ends && self.norm >= 1.0);
        let el = row([dec, middle, inc])
            .align(Align::Stretch)
            .h(self.height())
            .clip();
        plane::apply(el, &self.field())
    }

    fn button(&self, ui: &mut Ui, part: &'static str, mark: Symbol, spent: bool) -> El {
        let t = self.t;
        let id = self.id.join(part);
        let (h, p) = (hover(ui, t, id), press(ui, t, id));
        let state = State::interactive(h > 0.0, p > 0.0, ui.focus_visible(id), false);
        let surf = plane::surface(t, Role::Control, Role::Field, Emphasis::Quiet, state, h, p);
        let ink = t.tone(Tone::Dim).mix(surf.ink, h);
        let ink = if spent { ink.with_alpha(0.35) } else { ink };
        let verb = match mark {
            Symbol::Minus => "Decrease",
            _ => "Increase",
        };
        plane::apply(
            row([symbol(t, mark, ink)]).center().pad((t.space.xs, 0.0)),
            &surf,
        )
        .a11y(A11y::new(format!("{verb} {}", self.name), "button"))
        .cursor(Cursor::Pointer)
        .focusable()
        .id(id)
    }
}
